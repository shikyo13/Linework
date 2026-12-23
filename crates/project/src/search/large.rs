//! The large text files of a folder search, each searched in pieces on several
//! threads. The pieces of a file put together are what scanning it from start
//! to end finds. When they hold more than may be added to the results, that
//! scan goes on from the last piece there is room for, and so stops at the same
//! match as ever.
use super::*;
use linework_search::pieces::{self, Lines, Next, Search};
use std::sync::{atomic::AtomicUsize, OnceLock};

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
    /// The state of the file at its path right after all of it was searched; None when not all was.
    pub after: Option<Stamp>,
    /// For a replacement, the hash of a file with matches of which all was searched.
    pub digest: Option<blake3::Hash>,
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
    /// Which files have a match, and the hashes of those that are done.
    matched: Vec<AtomicBool>,
    digests: Vec<OnceLock<blake3::Hash>>,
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
        if !scan.hits.is_empty() {
            self.matched[file].store(true, Ordering::Relaxed);
        }
        let hits = self.hits.fetch_add(scan.hits.len(), Ordering::Relaxed) + scan.hits.len();
        let memory = self.memory.fetch_add(scan.memory, Ordering::Relaxed) + scan.memory;
        let full = scan.truncated || hits > self.allowance.hits || memory > self.allowance.memory;
        let filled = scan.truncated.then_some(self.allowance);
        let FileScan { hits, lines: rows, matched_lines, memory, .. } = scan;
        let found = PieceFound { start: lines.start(), end: at_line(lines.end(), 1 + before + held), hits, lines: rows, matched_lines, memory, filled, cancelled: self.cancel.load(Ordering::Relaxed) };
        (Some(found), if full { Next::Nothing } else { Next::RestOfFile })
    }

    /// Hashes a file as soon as it is done, so that cancelling the search keeps the files before it.
    fn finished(&self, file: usize) {
        if self.job.req.replacement.is_some() && self.matched[file].load(Ordering::Relaxed) {
            if let Ok(digest) = file_hash(&self.files[file].path, self.cancel) {
                let _ = self.digests[file].set(digest);
            }
        }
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
    let search = LargeSearch {
        job,
        files,
        allowance,
        cancel,
        hits: AtomicUsize::new(0),
        memory: AtomicUsize::new(0),
        matched: files.iter().map(|_| AtomicBool::new(false)).collect(),
        digests: files.iter().map(|_| OnceLock::new()).collect(),
    };
    let searched = pieces::search(&places, threads, cancel, &search);
    let given = |file: pieces::Searched<_, _>, digest: OnceLock<_>| {
        Some(SearchedFile { stamp: file.begun?.into(), after: file.done.map(Stamp::from), digest: digest.into_inner(), pieces: file.found })
    };
    searched.into_iter().zip(search.digests).map(|(file, digest)| given(file?, digest)).collect()
}
