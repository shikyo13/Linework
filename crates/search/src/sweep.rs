//! Search every file under a folder and report the matching lines.
//!
//! Walk, open each file, read it whole, search it. The large files can be left
//! to the caller, which may search them in pieces (`pieces`).
//! The byte search and the pattern engine are still the `memchr` and `regex`
//! crates here; the walk and the ignore rules are this crate's own.
use crate::account::{self, Step};
use crate::crew;
use crate::input::has_mark;
use crate::pieces;
use crate::read::{self, Reached, Reader};
use crate::turns::Turns;
use crate::walk::{self, Found};
use std::{
    ffi::OsString,
    os::windows::ffi::{OsStrExt, OsStringExt},
    path::{Path, PathBuf},
    sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering},
};
use windows_sys::Win32::Foundation::ERROR_NOT_ENOUGH_MEMORY;

pub use crate::matcher::Query;

/// What one thread gathers.
#[derive(Default)]
pub struct Gathered {
    pub out: Vec<u8>,
    /// Each file's part of `out`: its path relative to the root, and the range.
    pub parts: Vec<(String, std::ops::Range<usize>)>,
    pub files: u64,
    pub bytes: u64,
    pub matched_lines: u64,
    /// Matches counted by the caller's visit, and files with a selected line.
    pub matches: u64,
    pub files_matched: u64,
    /// For each part: the file's modified, accessed and created times, for --sort.
    pub times: Vec<(u64, u64, u64)>,
    /// Files `files_but_large` left to its caller.
    pub large: Vec<Large>,
    content: Vec<u8>,
}

/// A large file with no zero byte in its head, of which nothing has been searched.
pub struct Large {
    /// Relative to the walk's root, with `/` between names.
    pub path: String,
    /// The same file, absolute and to be opened by, also when its name is not valid Unicode.
    pub place: PathBuf,
    /// As the open file gave it: the folder lists an old size for one that a program is writing to.
    pub size: u64,
    /// Its modified, accessed and created times.
    pub times: (u64, u64, u64),
    /// Whether it starts with a byte-order mark, so that its text is not simply its bytes.
    pub marked: bool,
}

impl Gathered {
    /// What one of the files left to the caller gave when the caller searched it.
    pub fn of(file: Large, out: Vec<u8>, outcome: Outcome) -> Self {
        let printed = !out.is_empty();
        Self {
            parts: if printed { vec![(file.path, 0..out.len())] } else { Vec::new() },
            times: if printed { vec![file.times] } else { Vec::new() },
            out,
            files: 1,
            bytes: file.size,
            matched_lines: outcome.lines,
            matches: outcome.matches,
            files_matched: u64::from(outcome.lines > 0),
            ..Self::default()
        }
    }
}

/// One matching line of a file's bytes.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct LineHit {
    /// Counted from 1; 0 when the lines were not numbered.
    pub number: u64,
    /// The line is `bytes[start..end]`, without its line break.
    pub start: usize,
    pub end: usize,
}

/// Every line of `bytes` the query matches, in order, passed to `visit`.
/// A match may touch several lines; each is judged on its own, because a line
/// matches only if the pattern matches inside that line. With `numbered`, each
/// line carries its number, counted as the search moves forward.
pub fn matching_lines(query: &Query, bytes: &[u8], numbered: bool, mut visit: impl FnMut(LineHit)) -> u64 {
    let mut found = 0u64;
    let (mut counted, mut number) = (0usize, 1u64);
    let mut from = 0usize;
    while from <= bytes.len() {
        let Some((start, end)) = query.next(bytes, from) else { break };
        let mut line_start = memchr::memrchr(b'\n', &bytes[..start]).map_or(0, |at| at + 1);
        let last = end.max(start + 1).min(bytes.len());
        loop {
            let line_end = memchr::memchr(b'\n', &bytes[line_start..]).map_or(bytes.len(), |at| line_start + at);
            if line_start < bytes.len() && query.within(&bytes[line_start..line_end]) {
                found += 1;
                if numbered {
                    number += memchr::memchr_iter(b'\n', &bytes[counted..line_start]).count() as u64;
                    counted = line_start;
                }
                visit(LineHit { number: if numbered { number } else { 0 }, start: line_start, end: line_end });
            }
            from = line_end + 1;
            line_start = line_end + 1;
            if line_start >= last {
                break;
            }
        }
    }
    found
}

/// A line longer than this many bytes is shown as a part around its first
/// match, so one minified line cannot fill a screen or an agent's context.
pub const LONG_LINE: usize = 1000;
/// Of a long line: the bytes shown before its first match, and in all.
const SHOWN_BEFORE: usize = 150;
const SHOWN: usize = 800;

static CLIPPING: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(true);

/// Whether long lines are shown in part (the default) or whole.
pub fn set_clipping(on: bool) {
    CLIPPING.store(on, std::sync::atomic::Ordering::Relaxed);
}

/// The part of `line` to show when its first match starts at `at`: all of it
/// unless it is longer than `LONG_LINE`, otherwise about `SHOWN` bytes from a
/// little before the match, cut between characters.
pub fn clip(line: &[u8], at: usize) -> std::ops::Range<usize> {
    if line.len() <= LONG_LINE || !CLIPPING.load(std::sync::atomic::Ordering::Relaxed) {
        return 0..line.len();
    }
    let follows = |i: usize| i < line.len() && (0x80..0xC0).contains(&line[i]);
    let mut start = at.min(line.len()).saturating_sub(SHOWN_BEFORE);
    while follows(start) {
        start += 1;
    }
    let mut end = (start + SHOWN).min(line.len());
    while follows(end) {
        end -= 1;
    }
    start..end
}

/// Appends the part of `line` that `clip` shows, with how many bytes were left out on either side.
pub fn write_clipped(out: &mut Vec<u8>, line: &[u8], at: usize) {
    let shown = clip(line, at);
    if shown.start != 0 {
        out.extend_from_slice(format!("[{} bytes omitted] ", shown.start).as_bytes());
    }
    out.extend_from_slice(&line[shown.clone()]);
    if shown.end != line.len() {
        out.extend_from_slice(format!(" [{} bytes omitted]", line.len() - shown.end).as_bytes());
    }
}

/// Where the first match in a line starts, for showing a long line in part.
pub fn first_match(query: &Query, line: &[u8]) -> usize {
    if line.len() <= LONG_LINE {
        return 0;
    }
    query.next(line, 0).map_or(0, |(start, _)| start)
}

/// Formats one file's matching lines: called with the file's path relative to
/// the root, its bytes and its numbered matching lines, on the searching thread.
/// Returns how many of the lines it kept, which may be fewer when it filters.
pub type Format<'a> = dyn Fn(&str, &[u8], &[LineHit], &mut Vec<u8>) -> u64 + Sync + 'a;

/// Searches every text file the walk reports under `root` and hands each file
/// with matching lines to `format`, which writes that file's part of the
/// output. A file with a zero byte is passed over; UTF-16 text is searched as
/// UTF-8, and positions in the output are positions in that UTF-8 text.
pub fn tree_with(root: &Path, options: walk::Options, query: &Query, format: &Format<'_>) -> std::io::Result<Vec<Gathered>> {
    files(root, options, false, &|read: &FileRead, out: &mut Vec<u8>| {
        let checking = account::begin();
        let text = read::text(read.bytes, read.complete);
        account::end(Step::Binary, checking);
        let Some(content) = text else { return Outcome::default() };
        let mut hits = Vec::new();
        matching_lines(query, &content, true, |hit| hits.push(hit));
        if hits.is_empty() {
            return Outcome::default();
        }
        Outcome { lines: format(read.found.path, &content, &hits, out), matches: 0 }
    })
}

/// What one searching thread keeps: its results and the buffer it names files in.
type Scratch = (Gathered, Vec<u16>);

/// One file of a walk as read: where it is, and its bytes, which are all of it
/// unless reading stopped after a head that held a zero byte.
pub struct FileRead<'a> {
    pub found: &'a Found<'a>,
    pub bytes: &'a [u8],
    pub complete: bool,
}

/// What searching one file gave: selected lines and matches.
#[derive(Clone, Copy, Debug, Default)]
pub struct Outcome {
    pub lines: u64,
    pub matches: u64,
}

/// Searches one file read by `files`, appending its output.
pub type Visit<'a> = dyn Fn(&FileRead, &mut Vec<u8>) -> Outcome + Sync + 'a;

/// Reads every file the walk reports under `root` and hands it to `visit`
/// on the reading thread. With `whole`, a file whose head holds a zero byte
/// is read to its end too (binary files are then searched, not passed over).
pub fn files(root: &Path, options: walk::Options, whole: bool, visit: &Visit<'_>) -> std::io::Result<Vec<Gathered>> {
    let reader = reader(whole, options.threads);
    walked(root, options, &reader, visit)
}

/// `files`, except that a file large enough to be worth searching in pieces
/// and text by its head is not read on but listed in `Gathered::large`.
pub fn files_but_large(root: &Path, options: walk::Options, whole: bool, visit: &Visit<'_>) -> std::io::Result<Vec<Gathered>> {
    let reader = Reader { leave_over: pieces::worth_cutting(options.threads), ..reader(whole, options.threads) };
    walked(root, options, &reader, visit)
}

fn walked(root: &Path, options: walk::Options, reader: &Reader, visit: &Visit<'_>) -> std::io::Result<Vec<Gathered>> {
    walk::walk(root, options.reading(), Scratch::default, |scratch, found| visit_one(scratch, found, reader, visit))
        .map(|states| states.into_iter().map(|(gathered, ..)| gathered).collect())
}

/// `files` for a given list of files under `root` (paths relative to it, with their sizes); 0 threads for as many as suit it.
pub fn files_listed(root: &Path, list: &[(String, u64)], threads: usize, whole: bool, visit: &Visit<'_>) -> std::io::Result<Vec<Gathered>> {
    let base: Vec<u16> = std::path::absolute(root)?.as_os_str().encode_wide().collect();
    Ok(listed(list, threads, whole, visit, |(path, size), wide, visit| {
        wide.extend_from_slice(&base);
        wide.push(u16::from(b'\\'));
        wide.extend(path.encode_utf16().map(|unit| if unit == u16::from(b'/') { u16::from(b'\\') } else { unit }));
        visit(&Found { path, wide, size: *size, modified: 0, accessed: 0, created: 0 });
    }))
}

/// Reads whole the files that `files_but_large` left, as `files` would have.
pub fn files_left(list: &[Large], threads: usize, whole: bool, visit: &Visit<'_>) -> Vec<Gathered> {
    listed(list, threads, whole, visit, |file, wide, visit| {
        wide.extend(file.place.as_os_str().encode_wide());
        let (modified, accessed, created) = file.times;
        visit(&Found { path: &file.path, wide, size: file.size, modified, accessed, created });
    })
}

/// Reads each file of a list. `find` names one, with room to write its path in, and passes it on.
fn listed<T: Sync>(list: &[T], threads: usize, whole: bool, visit: &Visit<'_>, find: impl Fn(&T, &mut Vec<u16>, &mut dyn FnMut(&Found)) + Sync) -> Vec<Gathered> {
    if list.is_empty() {
        return Vec::new();
    }
    let (next, reader) = (AtomicUsize::new(0), reader(whole, threads));
    let threads = if threads == 0 { crew::reading_threads() } else { threads };
    crew::run(threads.min(list.len()), |member| {
        let mut scratch = Scratch::default();
        let mut wide = Vec::new();
        while let Some(file) = list.get(next.fetch_add(1, Ordering::Relaxed)) {
            member.found_work();
            wide.clear();
            find(file, &mut wide, &mut |found| visit_one(&mut scratch, found, &reader, visit));
        }
        scratch.0
    })
}
/// Reads for a search of a folder, which runs to its end: nothing stops it, and nobody watches how far it is.
fn reader(whole: bool, threads: usize) -> Reader<'static> {
    static NEVER: AtomicBool = AtomicBool::new(false);
    static UNWATCHED: AtomicU64 = AtomicU64::new(0);
    Reader { whole, sizes_fresh: true, leave_over: u64::MAX, stop: &NEVER, bytes: &UNWATCHED, turns: Turns::new(threads) }
}

fn visit_one((gathered, wide): &mut Scratch, found: &Found, reader: &Reader, visit: &Visit<'_>) {
    let mut content = std::mem::take(&mut gathered.content);
    wide.clear();
    wide.extend_from_slice(found.wide);
    wide.push(0);
    let reached = reader.file(wide, found.size, &mut content);
    // A file that cannot be opened is passed over; one left out for want of memory must not go unseen.
    assert!(!matches!(reached, Err(ERROR_NOT_ENOUGH_MEMORY)), "not enough memory to read {}", found.path);
    let times = (found.modified, found.accessed, found.created);
    if let Ok(Reached::Large(size)) = reached {
        let place = OsString::from_wide(found.wide).into();
        gathered.large.push(Large { path: found.path.to_owned(), place, size, times, marked: has_mark(&content) });
    }
    if let Ok(Reached::End { .. } | Reached::Head) = reached {
        gathered.files += 1;
        let complete = reader.whole || content.len() as u64 >= found.size;
        gathered.bytes += content.len() as u64;
        let from = gathered.out.len();
        let matching = account::begin();
        let outcome = visit(&FileRead { found, bytes: &content, complete }, &mut gathered.out);
        account::end(Step::Match, matching);
        gathered.matched_lines += outcome.lines;
        gathered.matches += outcome.matches;
        gathered.files_matched += u64::from(outcome.lines > 0);
        if gathered.out.len() > from {
            gathered.parts.push((found.path.to_owned(), from..gathered.out.len()));
            gathered.times.push(times);
        }
    }
    read::release(reached, &mut content);
    gathered.content = content;
}

/// How the files of a folder search are put in order.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Order {
    /// Path order ignoring letter case (lw's own).
    Path,
    /// Names compared as bytes, folder by folder (ripgrep's --sort path).
    Bytes,
    Modified,
    Accessed,
    Created,
}

/// Every file's part of the output in the order asked for, reversed with `reverse`.
pub fn ordered(gathered: &[Gathered], order: Order, reverse: bool) -> Vec<(&str, &[u8])> {
    let mut parts: Vec<(&str, &[u8], (u64, u64, u64))> = gathered
        .iter()
        .flat_map(|g| g.parts.iter().zip(&g.times).map(move |((path, range), times)| (path.as_str(), &g.out[range.clone()], *times)))
        .collect();
    match order {
        Order::Path => parts.sort_unstable_by(|a, b| a.0.to_lowercase().cmp(&b.0.to_lowercase()).then_with(|| a.0.cmp(b.0))),
        Order::Bytes => parts.sort_unstable_by(|a, b| a.0.split('/').cmp(b.0.split('/'))),
        // Ties keep path order, so the result is the same every time.
        Order::Modified => parts.sort_by(|a, b| a.2 .0.cmp(&b.2 .0).then_with(|| a.0.cmp(b.0))),
        Order::Accessed => parts.sort_by(|a, b| a.2 .1.cmp(&b.2 .1).then_with(|| a.0.cmp(b.0))),
        Order::Created => parts.sort_by(|a, b| a.2 .2.cmp(&b.2 .2).then_with(|| a.0.cmp(b.0))),
    }
    if reverse {
        parts.reverse();
    }
    parts.into_iter().map(|(p, out, _)| (p, out)).collect()
}

/// Every file's part of the output, ordered by path, so the same search gives
/// the same output whichever threads found what.
pub fn in_order(gathered: &[Gathered]) -> Vec<(&str, &[u8])> {
    let mut parts: Vec<(&str, &[u8])> =
        gathered.iter().flat_map(|g| g.parts.iter().map(move |(path, range)| (path.as_str(), &g.out[range.clone()]))).collect();
    parts.sort_unstable_by(|a, b| a.0.to_lowercase().cmp(&b.0.to_lowercase()).then_with(|| a.0.cmp(b.0)));
    parts
}

#[cfg(test)]
mod tests {
    use super::*;

    fn found(pattern: &str, plain: bool, text: &str) -> Vec<(u64, String)> {
        let query = Query::new(pattern, plain, false, false).unwrap();
        let mut lines = Vec::new();
        matching_lines(&query, text.as_bytes(), true, |hit| lines.push((hit.number, text[hit.start..hit.end].to_owned())));
        lines
    }

    #[test]
    fn each_matching_line_is_reported_once_with_its_number() {
        let pair = |n: u64, t: &str| (n, t.to_owned());
        assert_eq!(found("ab", true, "ab ab\nx\nab"), [pair(1, "ab ab"), pair(3, "ab")]);
        assert_eq!(found("x", true, "a\n\nx\n"), [pair(3, "x")]);
        assert_eq!(found("zz", true, "a\nb\n"), []);
        // A pattern never matches across a line end: \s stops at it, as in ripgrep.
        assert_eq!(found(r"a\s+b", false, "a\nb\na b\n"), [pair(3, "a b")]);
        assert_eq!(found(r"^b", false, "ab\nb\n"), [pair(2, "b")]);
        assert_eq!(found(r"b$", false, "ab\r\nb"), [pair(2, "b")]);
        // The last line needs no line break.
        assert_eq!(found("end", true, "x\nthe end"), [pair(2, "the end")]);
    }
}
