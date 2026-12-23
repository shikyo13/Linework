//! The large text files of a folder search, each searched in pieces on several
//! threads. The pieces of a file put together are what scanning it from start
//! to end finds. When they hold more than may be added to the results, that
//! scan goes on from the last piece there is room for, and so stops at the same
//! match as ever.
use super::*;
use linework_search::pieces::{self, Lines, Next, Search};
use std::sync::atomic::AtomicUsize;

/// A file whose text is its bytes, as far as its start tells.
pub(super) struct LargeFile {
    pub path: PathBuf,
    size: u64,
}

/// What searching a file in pieces gave.
pub(super) struct SearchedFile {
    pub pieces: Vec<PieceFound>,
    /// The state of the file before it was read.
    pub stamp: Stamp,
    /// Its state right after all of it was read; None when not all was.
    pub after: Option<Stamp>,
}

impl LargeFile {
    /// None for a file that is not UTF-8 text without a mark, or cannot be opened.
    pub fn at(path: &Path) -> Option<Self> {
        let size = fs::metadata(path).ok()?.len();
        matches!(text::open_text(path), Ok((_, Encoding::Utf8, 0))).then(|| Self { path: path.to_owned(), size })
    }
}

struct LargeSearch<'a> {
    job: &'a Job<'a>,
    files: &'a [LargeFile],
    allowance: Allowance,
    cancel: &'a AtomicBool,
    /// Matches and memory of all the pieces so far.
    hits: AtomicUsize,
    memory: AtomicUsize,
}

impl Search for LargeSearch<'_> {
    /// The line ends before a piece, as the editor counts them.
    type Held = u64;
    type Found = PieceFound;
    /// A word that is everywhere fills the results from the first piece.
    const FIRST_ALONE: bool = true;

    fn held(&self, lines: &Lines) -> Option<u64> {
        let text = std::str::from_utf8(lines.own()).ok()?.as_bytes();
        // A piece ends after a line feed or with the file, so no CRLF is cut in two.
        let lone = memchr::memchr_iter(b'\r', text).filter(|at| text.get(at + 1) != Some(&b'\n')).count();
        Some((memchr::memchr_iter(b'\n', text).count() + lone) as u64)
    }

    fn joined(&self, before: u64, held: u64) -> u64 {
        before + held
    }

    fn found(&self, file: usize, lines: &Lines, before: u64, held: u64) -> (Option<PieceFound>, Next) {
        let mut scan = FileScan::new(self.job, &self.files[file].path, self.allowance, self.cancel);
        scan.position = at_line(lines.start(), 1 + before);
        let mut searcher = self.job.plan.searcher(None).starting_at(lines.start(), before);
        searcher.piece(lines.text, lines.base, lines.from, lines.text.len(), true, &mut Piece { scan: &mut scan, buf: lines.text, base: lines.base });
        let hits = self.hits.fetch_add(scan.hits.len(), Ordering::Relaxed) + scan.hits.len();
        let memory = self.memory.fetch_add(scan.memory, Ordering::Relaxed) + scan.memory;
        let full = scan.truncated || hits > self.allowance.hits || memory > self.allowance.memory;
        let filled = scan.truncated.then_some(self.allowance);
        let FileScan { hits, lines: rows, matched_lines, memory, .. } = scan;
        let found = PieceFound { start: lines.start(), end: at_line(lines.end(), 1 + before + held), hits, lines: rows, matched_lines, memory, filled };
        (Some(found), if full { Next::Nothing } else { Next::RestOfFile })
    }
}

/// The start of a line.
fn at_line(offset: u64, line: u64) -> Position {
    Position { offset, line, line_start: offset, after_cr: false }
}

/// Searches `files` in pieces and returns what each gave, in their order: None
/// for one that was not begun, could not be read or is not UTF-8 text after all.
pub(super) fn search(job: &Job, files: &[LargeFile], allowance: Allowance, cancel: &AtomicBool) -> Vec<Option<SearchedFile>> {
    let places: Vec<_> = files.iter().map(|file| (file.path.clone(), file.size)).collect();
    let threads = job.settings.threads.unwrap_or_else(linework_search::crew::working_threads);
    let search = LargeSearch { job, files, allowance, cancel, hits: AtomicUsize::new(0), memory: AtomicUsize::new(0) };
    let searched = pieces::search(&places, threads, cancel, &search);
    let given = |file: pieces::Searched<_, _>| Some(SearchedFile { stamp: file.begun?.into(), after: file.done.map(Stamp::from), pieces: file.found });
    searched.into_iter().map(|file| file.and_then(given)).collect()
}
