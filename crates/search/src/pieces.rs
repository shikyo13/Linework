//! Large text files searched in pieces on several threads.
//!
//! A file is cut at line ends. Each piece is first looked through for what the
//! pieces after it need to know, such as how many lines it holds, and is
//! searched once that is known of all the pieces before it. What the pieces
//! give, put together in order, is what searching the whole file would have given.
//!
//! One set of threads takes the pieces of all the files in turn, so that many
//! files of 20 MB keep the threads as busy as one of 10 GB does.
use crate::{
    account::{self, Step},
    crew::{self, Member},
    input::read_at,
    turns::LARGE,
};
use std::{
    fs::{File, Metadata},
    io,
    path::PathBuf,
    sync::{
        atomic::{AtomicBool, AtomicUsize, Ordering},
        Condvar, Mutex, OnceLock, PoisonError,
    },
};

/// How much of the file one piece covers.
const PIECE: u64 = 4 << 20;
/// How far past a piece is read at first, to reach the end of its last line.
const REACH: usize = 64 << 10;

/// The size over which a file is searched faster in pieces than whole on this
/// many threads, 0 for as many as there are. One thread gains only from not
/// needing memory for the whole file, which starts to outweigh counting the
/// lines of every piece at about 24 MiB.
pub fn worth_cutting(threads: usize) -> u64 {
    if threads == 1 { 24 << 20 } else { LARGE }
}

/// The lines that start in one piece of a file.
pub struct Lines<'b> {
    /// Bytes of the file from `base`; the lines are `text[from..]`, and what is before them is there for patterns that look back.
    pub text: &'b [u8],
    pub base: u64,
    pub from: usize,
}

impl Lines<'_> {
    pub fn own(&self) -> &[u8] {
        &self.text[self.from..]
    }

    /// Where the first of them starts in the file.
    pub fn start(&self) -> u64 {
        self.base + self.from as u64
    }

    /// Where the last of them ends in the file.
    pub fn end(&self) -> u64 {
        self.base + self.text.len() as u64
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

    /// Whether the first piece of all is searched before the others are begun,
    /// for a search that often finds all it wants there.
    const FIRST_ALONE: bool = false;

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
    /// The state of the file when its first piece was begun; None when none was.
    pub begun: Option<Metadata>,
    /// Its state once its last piece had been read; None when not all were.
    pub done: Option<Metadata>,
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

/// Reads the lines that start in `start..end` into `buffer`; None when there
/// are none. What an earlier piece left in `buffer` is written over, because
/// clearing it first would take half as long as reading.
fn lines_of<'b>(file: &File, len: u64, start: u64, end: u64, buffer: &'b mut Vec<u8>) -> io::Result<Option<Lines<'b>>> {
    // From the byte before, which ends a line when one starts exactly at `start`.
    let base = start.saturating_sub(1);
    // Reads on from `have` bytes up to `to` in the file, and returns how many there are then.
    let fill = |buffer: &mut Vec<u8>, have: usize, to: u64| -> io::Result<usize> {
        let wanted = (to.min(len) - base) as usize;
        if buffer.len() < wanted {
            buffer.resize(wanted, 0);
        }
        if read_at(file, base + have as u64, &mut buffer[have..wanted])? != wanted - have {
            return Err(io::Error::new(io::ErrorKind::UnexpectedEof, "the file became shorter while it was read"));
        }
        Ok(wanted)
    };
    let mut reach = REACH;
    let mut have = fill(buffer, 0, end + reach as u64)?;
    let nominal = (end - base) as usize;
    let from = if start == 0 { 0 } else { memchr::memchr(b'\n', &buffer[..nominal]).map_or(nominal, |at| at + 1) };
    if from >= nominal {
        return Ok(None);
    }
    // The last line is the one that holds the piece's last byte.
    let mut looked = nominal - 1;
    let to = loop {
        if let Some(at) = memchr::memchr(b'\n', &buffer[looked..have]) {
            break looked + at + 1;
        }
        looked = have;
        if base + have as u64 == len {
            break have;
        }
        reach *= 2;
        have = fill(buffer, have, base + (have + reach) as u64)?;
    };
    Ok(Some(Lines { text: &buffer[..to], base, from }))
}

/// A file while its pieces are searched.
struct Underway<'f, H> {
    path: &'f PathBuf,
    /// The number of its first piece among those of all files.
    first: usize,
    pieces: usize,
    /// How many of its pieces are still to be read.
    unread: AtomicUsize,
    begun: OnceLock<Metadata>,
    done: OnceLock<Metadata>,
    /// Closed once nothing more of the file is to be searched.
    tally: Tally<H>,
    failed: AtomicBool,
}

impl<H: Copy + Default> Underway<'_, H> {
    /// Its size when its first piece was begun, however much is added to it
    /// later. The error is that it no longer has as many pieces as it was listed with.
    fn size(&self, handle: &File) -> Result<u64, ()> {
        let size = match self.begun.get() {
            Some(begun) => begun.len(),
            None => {
                let now = handle.metadata().map_err(drop)?;
                self.begun.get_or_init(|| now).len()
            }
        };
        if size.div_ceil(PIECE) as usize == self.pieces { Ok(size) } else { Err(()) }
    }

    /// Searches one piece of this file, which has the number `number`. The error is that it cannot be searched in pieces.
    fn piece<S: Search<Held = H>>(&self, number: usize, piece: usize, search: &S, handle: &File, buffer: &mut Vec<u8>) -> Result<(Option<S::Found>, Next), ()> {
        let size = self.size(handle)?;
        let start = piece as u64 * PIECE;
        let joined = |before, held| search.joined(before, held);
        let reading = account::begin();
        let lines = lines_of(handle, size, start, (start + PIECE).min(size), buffer).map_err(drop)?;
        account::end(Step::FileRead, reading);
        if self.unread.fetch_sub(1, Ordering::AcqRel) == 1 {
            let _ = self.done.set(handle.metadata().map_err(drop)?);
        }
        let Some(lines) = lines else {
            self.tally.add(piece, H::default(), joined);
            return Ok((None, Next::RestOfFile));
        };
        let held = search.held(&lines).ok_or(())?;
        self.tally.add(piece, held, joined);
        let waiting = account::begin();
        let before = self.tally.before(piece);
        account::end(Step::Wait, waiting);
        let Some(before) = before else { return Ok((None, Next::RestOfFile)) };
        let matching = account::begin();
        let found = search.found(number, &lines, before, held);
        account::end(Step::Match, matching);
        Ok(found)
    }
}

/// Closes a file that no more pieces are read from.
fn close(file: File) {
    let closing = account::begin();
    drop(file);
    account::end(Step::FileClose, closing);
}

/// Searches `files`, given with their sizes, on `threads` threads and returns
/// what each gave, in their order: None for one that could not be read, has
/// another size by now, or cannot be searched in pieces. Once `stop` is set no further piece is started.
pub fn search<S: Search>(files: &[(PathBuf, u64)], threads: usize, stop: &AtomicBool, search: &S) -> Vec<Option<Searched<S::Found, S::Held>>> {
    let mut pieces = 0;
    let underway: Vec<Underway<S::Held>> = files
        .iter()
        .map(|(path, size)| {
            let own = size.div_ceil(PIECE) as usize;
            pieces += own;
            Underway {
                path,
                first: pieces - own,
                pieces: own,
                unread: AtomicUsize::new(own),
                begun: OnceLock::new(),
                done: OnceLock::new(),
                tally: Tally::new(own),
                failed: AtomicBool::new(false),
            }
        })
        .collect();
    if files.is_empty() {
        return Vec::new();
    }
    let (next, ended) = (AtomicUsize::new(0), AtomicBool::new(false));
    // One thread's work: the next piece that nobody has taken, until those before `end` are gone.
    let work = |member: &mut Member, end: usize| {
        let (mut found, mut buffer) = (Vec::new(), Vec::new());
        let mut open: Option<(usize, File)> = None;
        while !stop.load(Ordering::Relaxed) && !ended.load(Ordering::Relaxed) && !member.abandoned() {
            let Ok(piece) = next.fetch_update(Ordering::Relaxed, Ordering::Relaxed, |piece| (piece < end).then_some(piece + 1)) else { break };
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
                    other => {
                        if let Some((_, handle)) = other {
                            close(handle);
                        }
                        let opening = account::begin();
                        let handle = File::open(file.path);
                        account::end(Step::FileOpen, opening);
                        handle.map_err(drop)?
                    }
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
        if let Some((_, handle)) = open {
            close(handle);
        }
        found
    };
    let mut parts: Vec<(usize, usize, S::Found)> = Vec::new();
    if S::FIRST_ALONE {
        parts.extend(crew::run(1, |member| work(member, pieces.min(1))).into_iter().flatten());
    }
    parts.extend(crew::run(threads.min(pieces), |member| work(member, pieces)).into_iter().flatten());
    parts.sort_unstable_by_key(|(piece, ..)| *piece);
    let mut searched: Vec<_> = underway
        .into_iter()
        .map(|file| {
            let sums = file.tally.sums.into_inner().unwrap_or_else(PoisonError::into_inner);
            let held = sums.before.last().copied().unwrap_or_default();
            (!file.failed.into_inner()).then_some(Searched { found: Vec::new(), held, begun: file.begun.into_inner(), done: file.done.into_inner() })
        })
        .collect();
    for (_, number, given) in parts {
        if let Some(file) = &mut searched[number] {
            file.found.push(given);
        }
    }
    searched
}
