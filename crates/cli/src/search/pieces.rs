//! The large text files of a folder, searched in pieces on several threads.
//!
//! A file is cut at line ends, and each piece goes through the same searcher
//! and printer as a file searched whole, so the pieces put together are what
//! the whole file would have printed. A piece is searched once the lines before
//! it are counted and it is known that no zero byte lies before it, because
//! such a byte ends the search of a file found in a folder.
//!
//! One set of threads takes the pieces of all the files in turn, so that many
//! files of 20 MB keep the threads as busy as one of 10 GB does.
use crate::{
    chunks::{count_byte, read_at},
    printer::FileOut,
};
use linework_search::{crew, plan::Plan};
use std::{
    fs::File,
    io,
    path::PathBuf,
    sync::{
        atomic::{AtomicBool, AtomicUsize, Ordering},
        Condvar, Mutex, PoisonError,
    },
};

/// How much of the file one piece covers.
const PIECE: u64 = 4 << 20;
/// How far past a piece is read at first, to reach the end of its last line.
const REACH: usize = 64 << 10;

/// What lies before a place in the file.
#[derive(Clone, Copy, Default)]
struct Before {
    lines: u64,
    zero: Option<u64>,
}

/// Adds up what the pieces hold, in the order of the file.
struct Tally {
    sums: Mutex<Sums>,
    moved: Condvar,
    /// Set when not every piece will be read, so that no thread waits for one.
    closed: AtomicBool,
}

struct Sums {
    /// What each piece holds, once it has been read.
    held: Vec<Option<Before>>,
    /// What lies before piece 0, 1, and so on, as far as it is known.
    before: Vec<Before>,
}

impl Tally {
    fn new(pieces: usize) -> Self {
        Self { sums: Mutex::new(Sums { held: vec![None; pieces], before: vec![Before::default()] }), moved: Condvar::new(), closed: AtomicBool::new(false) }
    }

    fn add(&self, piece: usize, held: Before) {
        let mut sums = self.sums.lock().unwrap_or_else(PoisonError::into_inner);
        sums.held[piece] = Some(held);
        while let Some(&Some(held)) = sums.held.get(sums.before.len() - 1) {
            let before = sums.before[sums.before.len() - 1];
            sums.before.push(Before { lines: before.lines + held.lines, zero: before.zero.or(held.zero) });
        }
        self.moved.notify_all();
    }

    /// What lies before a piece, waiting for the pieces before it to be read; None when one of them never will be.
    fn before(&self, piece: usize) -> Option<Before> {
        let sums = self.sums.lock().unwrap_or_else(PoisonError::into_inner);
        let waiting = |sums: &mut Sums| sums.before.len() <= piece && !self.closed.load(Ordering::Relaxed);
        self.moved.wait_while(sums, waiting).unwrap_or_else(PoisonError::into_inner).before.get(piece).copied()
    }

    /// The first zero byte in the pieces read.
    fn zero(self) -> Option<u64> {
        self.sums.into_inner().unwrap_or_else(PoisonError::into_inner).before.last().and_then(|before| before.zero)
    }

    fn close(&self) {
        let _sums = self.sums.lock().unwrap_or_else(PoisonError::into_inner);
        self.closed.store(true, Ordering::Relaxed);
        self.moved.notify_all();
    }
}

/// Closes the tally when the thread holding it unwinds from a panic.
struct CloseOnPanic<'a>(&'a Tally);

impl Drop for CloseOnPanic<'_> {
    fn drop(&mut self) {
        if std::thread::panicking() {
            self.0.close();
        }
    }
}

/// The lines that start in one piece of the file.
struct Lines<'b> {
    /// Bytes of the file from `base`; the lines are `text[from..]`, and what is before them is there for patterns that look back.
    text: &'b [u8],
    base: u64,
    from: usize,
    /// Whether the last of them is the file's last line.
    last: bool,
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

/// A file to search, and its output, which is added to.
pub struct LargeFile<'a> {
    pub path: PathBuf,
    pub size: u64,
    pub out: FileOut<'a>,
}

/// How a file's search ended.
pub enum Ended {
    /// At its end or its first zero byte, or at the first match when no more is asked for.
    Searched { zero: Option<u64> },
    /// It could not be read to its end; its output is not complete.
    Failed,
}

/// A file while its pieces are searched.
struct Searched<'f, 'a> {
    file: &'f LargeFile<'a>,
    /// The number of its first piece among those of all files.
    first: usize,
    /// Closed once nothing more of the file is to be searched.
    tally: Tally,
    failed: AtomicBool,
}

impl<'a> Searched<'_, 'a> {
    /// Searches one piece; None when nothing of it is to be searched.
    fn piece(&self, piece: usize, plan: &Plan, zero_ends: bool, handle: &File, buffer: &mut Vec<u8>) -> io::Result<Option<FileOut<'a>>> {
        let start = piece as u64 * PIECE;
        let Some(lines) = lines_of(handle, self.file.size, start, (start + PIECE).min(self.file.size), buffer)? else {
            self.tally.add(piece, Before::default());
            return Ok(None);
        };
        let own = &lines.text[lines.from..];
        let zero = if zero_ends { memchr::memchr(0, own) } else { None };
        self.tally.add(piece, Before { lines: count_byte(own, b'\n'), zero: zero.map(|at| lines.base + (lines.from + at) as u64) });
        let Some(before) = self.tally.before(piece).filter(|before| before.zero.is_none()) else { return Ok(None) };
        // The line with the zero byte is not searched.
        let to = zero.map_or(lines.text.len(), |at| lines.from + memchr::memrchr(b'\n', &own[..at]).map_or(0, |end| end + 1));
        let mut found = self.file.out.piece();
        let first = lines.base + lines.from as u64;
        plan.searcher(None).starting_at(first, before.lines).piece(lines.text, lines.base, lines.from, to, lines.last || zero.is_some(), &mut found);
        Ok(Some(found))
    }
}

/// What is left to search after a match, when the output asks for no more than one.
#[derive(Clone, Copy, PartialEq, Eq)]
pub enum AfterMatch {
    /// The rest of the file, for a zero byte that would change the answer.
    RestOfFile,
    OtherFiles,
    Nothing,
}

/// Searches `files` on `threads` threads, each up to its first zero byte when
/// `zero_ends` is set, and returns their output and how each search ended.
/// Once `stop` is set, here or elsewhere, no further piece is started.
pub fn search<'a>(files: Vec<LargeFile<'a>>, plan: &Plan, threads: usize, zero_ends: bool, after_match: AfterMatch, stop: &AtomicBool) -> Vec<(FileOut<'a>, Ended)> {
    let mut pieces = 0;
    let searched: Vec<Searched> = files
        .iter()
        .map(|file| {
            let own = file.size.div_ceil(PIECE) as usize;
            pieces += own;
            Searched { file, first: pieces - own, tally: Tally::new(own), failed: AtomicBool::new(false) }
        })
        .collect();
    let next = AtomicUsize::new(0);
    let parts = crew::run(threads.min(pieces), |member| {
        let (mut found, mut buffer) = (Vec::new(), Vec::new());
        let mut open: Option<(usize, File)> = None;
        while !stop.load(Ordering::Relaxed) && !member.abandoned() {
            let piece = next.fetch_add(1, Ordering::Relaxed);
            if piece >= pieces {
                break;
            }
            member.found_work();
            let at = searched.partition_point(|file| file.first <= piece) - 1;
            let file = &searched[at];
            let _close = CloseOnPanic(&file.tally);
            if file.tally.closed.load(Ordering::Relaxed) {
                continue;
            }
            let mut one = || -> io::Result<Option<FileOut<'a>>> {
                let handle = match open.take() {
                    Some((held, handle)) if held == at => handle,
                    _ => File::open(&file.file.path)?,
                };
                file.piece(piece - file.first, plan, zero_ends, &open.insert((at, handle)).1, &mut buffer)
            };
            match one() {
                Ok(Some(out)) => {
                    if out.satisfied() && after_match != AfterMatch::RestOfFile {
                        file.tally.close();
                        if after_match == AfterMatch::Nothing {
                            stop.store(true, Ordering::Relaxed);
                        }
                    }
                    found.push((piece, at, out));
                }
                Ok(None) => {}
                Err(_) => {
                    file.failed.store(true, Ordering::Relaxed);
                    file.tally.close();
                }
            }
        }
        found
    });
    let mut parts: Vec<(usize, usize, FileOut)> = parts.into_iter().flatten().collect();
    parts.sort_unstable_by_key(|(piece, ..)| *piece);
    let ended: Vec<Ended> = searched
        .into_iter()
        .map(|file| if file.failed.into_inner() { Ended::Failed } else { Ended::Searched { zero: file.tally.zero() } })
        .collect();
    let mut done: Vec<(FileOut, Ended)> = files.into_iter().map(|file| file.out).zip(ended).collect();
    for (_, at, piece) in parts {
        // A file searched whole ends at the first line when that is all that is asked for.
        if !done[at].0.satisfied() {
            done[at].0.add_piece(piece);
        }
    }
    done
}
