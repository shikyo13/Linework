//! Large text files searched in pieces on several threads.
//!
//! A file is cut at line ends. Each piece is first looked through for what the
//! pieces after it need to know, such as how many lines it holds, and is
//! searched once that is known of all the pieces before it. What the pieces
//! give, put together in order, is what searching the whole file would have given.
//!
//! One set of threads takes the pieces of all the files in turn, so that many
//! files of 20 MB keep the threads as busy as one of 10 GB does.
use crate::{crew, input::read_at};
use std::{
    fs::File,
    io,
    path::PathBuf,
    sync::{
        atomic::{AtomicBool, AtomicUsize, Ordering},
        Condvar, Mutex, PoisonError,
    },
};

/// Files larger than this are worth cutting.
pub use crate::read::LARGE;

/// How much of the file one piece covers.
const PIECE: u64 = 4 << 20;
/// How far past a piece is read at first, to reach the end of its last line.
const REACH: usize = 64 << 10;

/// The lines that start in one piece of a file.
pub struct Lines<'b> {
    /// Bytes of the file from `base`; the lines are `text[from..]`, and what is before them is there for patterns that look back.
    pub text: &'b [u8],
    pub base: u64,
    pub from: usize,
    /// Whether the last of them is the file's last line.
    pub last: bool,
}

impl Lines<'_> {
    pub fn own(&self) -> &[u8] {
        &self.text[self.from..]
    }

    /// Where the first of them starts in the file.
    pub fn start(&self) -> u64 {
        self.base + self.from as u64
    }
}

/// What is left to search after a piece.
#[derive(Clone, Copy, PartialEq, Eq)]
pub enum Next {
    RestOfFile,
    OtherFiles,
    Nothing,
}

/// What a search does with each piece.
pub trait Search: Sync {
    /// What a stretch of a file holds that the search of later pieces needs to know.
    type Held: Copy + Default + Send;
    /// What searching a piece gives.
    type Found: Send;

    /// What a piece holds; None when its file cannot be searched in pieces after all.
    fn held(&self, lines: &Lines) -> Option<Self::Held>;

    /// What a stretch and the one after it hold together.
    fn joined(&self, before: Self::Held, held: Self::Held) -> Self::Held;

    /// Searches a piece of the file with this number, knowing what lies before the piece and what it holds.
    fn found(&self, file: usize, lines: &Lines, before: Self::Held, held: Self::Held) -> (Option<Self::Found>, Next);
}

/// What the search of one file gave.
pub struct Searched<F, H> {
    /// What its pieces gave, in the order of the file.
    pub found: Vec<F>,
    /// What the file holds up to the first piece that was not read.
    pub held: H,
    /// Whether every piece was searched, which is not so when the search ended early.
    pub complete: bool,
}

/// Adds up what the pieces hold, in the order of the file.
struct Tally<H> {
    sums: Mutex<Sums<H>>,
    moved: Condvar,
    /// Set when not every piece will be read, so that no thread waits for one.
    closed: AtomicBool,
}

struct Sums<H> {
    /// What each piece holds, once it has been read.
    held: Vec<Option<H>>,
    /// What lies before piece 0, 1, and so on, as far as it is known.
    before: Vec<H>,
}

impl<H: Copy + Default> Tally<H> {
    fn new(pieces: usize) -> Self {
        Self { sums: Mutex::new(Sums { held: vec![None; pieces], before: vec![H::default()] }), moved: Condvar::new(), closed: AtomicBool::new(false) }
    }

    fn add(&self, piece: usize, held: H, joined: impl Fn(H, H) -> H) {
        let mut sums = self.sums.lock().unwrap_or_else(PoisonError::into_inner);
        sums.held[piece] = Some(held);
        while let Some(&Some(held)) = sums.held.get(sums.before.len() - 1) {
            let before = sums.before[sums.before.len() - 1];
            sums.before.push(joined(before, held));
        }
        self.moved.notify_all();
    }

    /// What lies before a piece, waiting for the pieces before it to be read; None when one of them never will be.
    fn before(&self, piece: usize) -> Option<H> {
        let sums = self.sums.lock().unwrap_or_else(PoisonError::into_inner);
        let waiting = |sums: &mut Sums<H>| sums.before.len() <= piece && !self.closed.load(Ordering::Relaxed);
        self.moved.wait_while(sums, waiting).unwrap_or_else(PoisonError::into_inner).before.get(piece).copied()
    }

    fn close(&self) {
        let _sums = self.sums.lock().unwrap_or_else(PoisonError::into_inner);
        self.closed.store(true, Ordering::Relaxed);
        self.moved.notify_all();
    }
}

/// Closes the tally when the thread holding it unwinds from a panic.
struct CloseOnPanic<'a, H: Copy + Default>(&'a Tally<H>);

impl<H: Copy + Default> Drop for CloseOnPanic<'_, H> {
    fn drop(&mut self) {
        if std::thread::panicking() {
            self.0.close();
        }
    }
}

/// Reads the lines that start in `start..end` into `buffer`; None when there are none.
fn lines_of<'b>(file: &File, len: u64, start: u64, end: u64, buffer: &'b mut Vec<u8>) -> io::Result<Option<Lines<'b>>> {
    // From the byte before, which ends a line when one starts exactly at `start`.
    let base = start.saturating_sub(1);
    let fill = |buffer: &mut Vec<u8>, to: u64| -> io::Result<()> {
        let have = buffer.len();
        buffer.resize((to.min(len) - base) as usize, 0);
        let wanted = buffer.len() - have;
        if read_at(file, base + have as u64, &mut buffer[have..])? != wanted {
            return Err(io::Error::new(io::ErrorKind::UnexpectedEof, "the file became shorter while it was read"));
        }
        Ok(())
    };
    buffer.clear();
    let mut reach = REACH;
    fill(buffer, end + reach as u64)?;
    let nominal = (end - base) as usize;
    let from = if start == 0 { 0 } else { memchr::memchr(b'\n', &buffer[..nominal]).map_or(nominal, |at| at + 1) };
    if from >= nominal {
        return Ok(None);
    }
    // The last line is the one that holds the piece's last byte.
    let mut looked = nominal - 1;
    let to = loop {
        if let Some(at) = memchr::memchr(b'\n', &buffer[looked..]) {
            break looked + at + 1;
        }
        looked = buffer.len();
        if base + looked as u64 == len {
            break looked;
        }
        reach *= 2;
        fill(buffer, base + looked as u64 + reach as u64)?;
    };
    Ok(Some(Lines { text: &buffer[..to], base, from, last: base + to as u64 == len }))
}

/// A file while its pieces are searched.
struct Underway<'f, H> {
    path: &'f PathBuf,
    size: u64,
    /// The number of its first piece among those of all files.
    first: usize,
    /// Closed once nothing more of the file is to be searched.
    tally: Tally<H>,
    failed: AtomicBool,
}

impl<H: Copy + Default> Underway<'_, H> {
    /// Searches one piece of this file, which has the number `number`. The error is that it cannot be searched in pieces.
    fn piece<S: Search<Held = H>>(&self, number: usize, piece: usize, search: &S, handle: &File, buffer: &mut Vec<u8>) -> Result<(Option<S::Found>, Next), ()> {
        let start = piece as u64 * PIECE;
        let joined = |before, held| search.joined(before, held);
        let Some(lines) = lines_of(handle, self.size, start, (start + PIECE).min(self.size), buffer).map_err(drop)? else {
            self.tally.add(piece, H::default(), joined);
            return Ok((None, Next::RestOfFile));
        };
        let held = search.held(&lines).ok_or(())?;
        self.tally.add(piece, held, joined);
        Ok(self.tally.before(piece).map_or((None, Next::RestOfFile), |before| search.found(number, &lines, before, held)))
    }
}

/// Searches `files`, given with their sizes, on `threads` threads and returns
/// what each gave, in their order: None for one that could not be read or
/// cannot be searched in pieces. Once `stop` is set no further piece is started.
pub fn search<S: Search>(files: &[(PathBuf, u64)], threads: usize, stop: &AtomicBool, search: &S) -> Vec<Option<Searched<S::Found, S::Held>>> {
    let mut pieces = 0;
    let underway: Vec<Underway<S::Held>> = files
        .iter()
        .map(|(path, size)| {
            let own = size.div_ceil(PIECE) as usize;
            pieces += own;
            Underway { path, size: *size, first: pieces - own, tally: Tally::new(own), failed: AtomicBool::new(false) }
        })
        .collect();
    let (next, ended) = (AtomicUsize::new(0), AtomicBool::new(false));
    let parts = crew::run(threads.min(pieces), |member| {
        let (mut found, mut buffer) = (Vec::new(), Vec::new());
        let mut open: Option<(usize, File)> = None;
        while !stop.load(Ordering::Relaxed) && !ended.load(Ordering::Relaxed) && !member.abandoned() {
            let piece = next.fetch_add(1, Ordering::Relaxed);
            if piece >= pieces {
                break;
            }
            member.found_work();
            let number = underway.partition_point(|file| file.first <= piece) - 1;
            let file = &underway[number];
            let _close = CloseOnPanic(&file.tally);
            if file.tally.closed.load(Ordering::Relaxed) {
                continue;
            }
            let mut one = || {
                let handle = match open.take() {
                    Some((held, handle)) if held == number => handle,
                    _ => File::open(file.path).map_err(drop)?,
                };
                file.piece(number, piece - file.first, search, &open.insert((number, handle)).1, &mut buffer)
            };
            match one() {
                Ok((given, then)) => {
                    found.extend(given.map(|given| (piece, number, given)));
                    if then != Next::RestOfFile {
                        file.tally.close();
                    }
                    if then == Next::Nothing {
                        ended.store(true, Ordering::Relaxed);
                    }
                }
                Err(()) => {
                    file.failed.store(true, Ordering::Relaxed);
                    file.tally.close();
                }
            }
        }
        found
    });
    let mut parts: Vec<(usize, usize, S::Found)> = parts.into_iter().flatten().collect();
    parts.sort_unstable_by_key(|(piece, ..)| *piece);
    let mut searched: Vec<_> = underway
        .into_iter()
        .map(|file| {
            let sums = file.tally.sums.into_inner().unwrap_or_else(PoisonError::into_inner);
            let held = sums.before.last().copied().unwrap_or_default();
            let complete = sums.before.len() > sums.held.len() && !file.tally.closed.into_inner();
            (!file.failed.into_inner()).then_some(Searched { found: Vec::new(), held, complete })
        })
        .collect();
    for (_, number, given) in parts {
        if let Some(file) = &mut searched[number] {
            file.found.push(given);
        }
    }
    searched
}
