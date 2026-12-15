//! Reading that saves an agent a round trip.
//!
//! A program that works on code through a model pays for each command with a
//! turn of the model, which costs it seconds where the command costs
//! milliseconds. Three habits make turns that one richer command can spare:
//! reading a file a screenful at a time to find where something is (`lw
//! outline` says where everything is), finding a name and then reading the
//! lines around it (`lw show` prints the whole definition, of several names at once), and reading
//! several parts of a file or several files one after another (`lw lines`
//! takes many ranges and files at once, with line numbers on request).
use crate::report;
use linework_search::settings::Settings;
use linework_storage::Document;
use std::{cell::OnceCell, io::{Read, Write}, path::Path};

fn io(e: std::io::Error) -> String {
    e.to_string()
}

/// A file's text for the outline, or why it has none.
pub(crate) fn code(path: &str) -> Result<String, String> {
    // Refuse a large log before allocating it. Bound the read as well in case
    // the file grows after the length check.
    let limit = linework_project::MAX_SYMBOL_SOURCE;
    let too_large = || format!("{path} is over the {} MiB that code is parsed for", limit >> 20);
    let file = std::fs::File::open(path).map_err(|e| format!("{path}: {e}"))?;
    let len = file.metadata().map_err(|e| format!("{path}: {e}"))?.len();
    if len > limit as u64 {
        return Err(too_large());
    }
    let mut bytes = Vec::with_capacity(len as usize);
    file.take(limit as u64 + 1).read_to_end(&mut bytes).map_err(|e| format!("{path}: {e}"))?;
    if bytes.len() > limit {
        return Err(too_large());
    }
    // UTF-16 with its byte-order mark is read as a folder search reads it.
    let wide = |little: bool| {
        let units: Vec<u16> = bytes[2..].chunks_exact(2).map(|p| if little { u16::from_le_bytes([p[0], p[1]]) } else { u16::from_be_bytes([p[0], p[1]]) }).collect();
        String::from_utf16(&units).map_err(|_| format!("{path}: not valid UTF-16 text"))
    };
    match bytes.get(..2) {
        // FF FE 00 00 is UTF-32's mark, which a folder search does not read as UTF-16 either.
        Some([0xFF, 0xFE]) if bytes.get(2..4) != Some(&[0, 0]) => wide(true),
        Some([0xFE, 0xFF]) => wide(false),
        _ => String::from_utf8(bytes).map_err(|_| format!("{path}: not UTF-8 text")),
    }
}

fn line_count(text: &str) -> usize {
    text.split_inclusive('\n').count()
}

/// `lw outline FILE...`: every definition with the lines it spans.
pub fn outline(s: &Settings, files: &[String], mut out: &mut dyn Write) -> Result<i32, String> {
    let mut any = false;
    let mut budget = report::Budget::new(s.budget);
    let mut row = Vec::new();
    'files: for (index, path) in files.iter().enumerate() {
        let text = code(path)?;
        let parts = linework_project::outline(Path::new(path), &text);
        any |= !parts.is_empty();
        if s.json {
            for (depth, part) in &parts {
                let value = serde_json::json!({"path": path, "line": part.line, "end_line": part.end_line, "kind": part.kind, "name": part.name, "depth": depth});
                row.clear();
                writeln!(row, "{value}").map_err(io)?;
                if !budget.write(&mut out, &row).map_err(io)? {
                    break 'files;
                }
            }
            continue;
        }
        row.clear();
        writeln!(row, "{}{path}: {} lines", if index > 0 { "\n" } else { "" }, line_count(&text)).map_err(io)?;
        if !budget.write(&mut out, &row).map_err(io)? {
            break;
        }
        if parts.is_empty() {
            crate::note(format!("lw: {path}: no outline for this kind of file"));
        }
        let width = parts.iter().map(|(_, part)| format!("{}-{}", part.line, part.end_line).len()).max().unwrap_or(0);
        for (depth, part) in &parts {
            let span = format!("{}-{}", part.line, part.end_line);
            row.clear();
            writeln!(row, "{span:>width$}  {:indent$}{} {}", "", part.kind, part.name, indent = depth * 2).map_err(io)?;
            if !budget.write(&mut out, &row).map_err(io)? {
                break 'files;
            }
        }
    }
    if budget.cut {
        crate::note(format!("lw: output cut at {} bytes (--budget)", budget.written));
    }
    Ok(i32::from(!any))
}

/// Reuse the text, parse and line slices within one show request. A miss
/// can often be answered without parsing or splitting the source at all.
pub(crate) struct ShowSource<'a> {
    path: &'a str,
    text: &'a str,
    definitions: OnceCell<linework_project::FileDefinitions<'a>>,
    lines: OnceCell<Vec<&'a str>>,
}

impl<'a> ShowSource<'a> {
    pub(crate) fn new(path: &'a str, text: &'a str) -> Self {
        Self { path, text, definitions: OnceCell::new(), lines: OnceCell::new() }
    }
}

/// The definitions of `name` in one file's text: (kind, first line, last line), in order. With an `owner`, only
/// those inside a definition of that name; `show` falls back to every definition, across all its paths, when none
/// is (the outline does not name every enclosing block, a Rust `impl` among them).
fn definitions_of(source: &ShowSource<'_>, name: &str, owner: Option<&str>) -> Vec<(String, u64, u64)> {
    let text = source.text;
    if !text.contains(name) {
        return Vec::new();
    }
    let definitions = source.definitions.get_or_init(|| linework_project::FileDefinitions::new(Path::new(source.path), text));
    let mut found: Vec<(bool, String, u64, u64)> = Vec::new();
    for (place, chain) in definitions.named(name) {
        // The definition around the name where the outline knows its extent, else the line it is on.
        let (first, last) = match chain.last() {
            Some(scope) if scope.name == name => (scope.line, scope.end_line),
            _ => (place.line, place.line),
        };
        // Inside a definition of the owner, or written with the owner before the name, as C++ and PHP write a
        // method defined outside its class (double Circle::area() { ... }).
        let owned = owner.is_some_and(|owner| {
            let written = text[..place.offset].trim_end_matches([':', '.', '#']);
            let joined = written.len() < place.offset;
            chain.iter().rev().skip(1).any(|scope| scope.name == owner)
                || (joined && written.ends_with(owner) && !written[..written.len() - owner.len()].ends_with(|c: char| c.is_alphanumeric() || c == '_'))
        });
        if !found.iter().any(|known| known.2 == first && known.3 == last) {
            found.push((owned, place.definition.unwrap_or_default(), first, last));
        }
    }
    found.into_iter().filter(|known| known.0 || owner.is_none()).map(|(_, kind, first, last)| (kind, first, last)).collect()
}

/// `Type::name`, `Type.name` and `Type#name` as (the owner, the name): how code and people write a method.
fn qualified(name: &str) -> Option<(&str, &str)> {
    let at = name.rfind(|c| matches!(c, ':' | '.' | '#'))?;
    let owner = name[..at].trim_end_matches(':').rsplit(|c| matches!(c, ':' | '.' | '#')).next()?;
    (!owner.is_empty() && at + 1 < name.len()).then(|| (owner, &name[at + 1..]))
}

/// One file's definitions of `name`, written whole with their line numbers. Returns how many.
fn show_file(out: &mut Vec<u8>, json: bool, source: &ShowSource<'_>, name: &str, owner: Option<&str>) -> u64 {
    let shown = source.path;
    let found = definitions_of(source, name, owner);
    if found.is_empty() {
        return 0;
    }
    let lines = source.lines.get_or_init(|| source.text.split_inclusive('\n').collect());
    for (kind, first, last) in &found {
        let body = &lines[(*first as usize - 1).min(lines.len())..(*last as usize).min(lines.len())];
        if json {
            let value = serde_json::json!({"path": shown, "name": name, "kind": kind, "line": first, "end_line": last, "text": body.concat()});
            out.extend_from_slice(format!("{value}\n").as_bytes());
            continue;
        }
        if !out.is_empty() {
            out.extend_from_slice(b"--\n");
        }
        out.extend_from_slice(format!("{shown}:{first}-{last}  {kind} {name}\n").as_bytes());
        for (number, line) in (*first..).zip(body) {
            out.extend_from_slice(format!("{number}:{line}").as_bytes());
            if !line.ends_with(['\n', '\r']) {
                out.push(b'\n');
            }
        }
    }
    found.len() as u64
}

/// One name's definitions under `target`, each whole, appended to `part`. Returns how many.
fn show_name(json: bool, name: &str, owner: Option<&str>, target: &str, walk: linework_search::walk::Options<'_>, part: &mut Vec<u8>) -> Result<u64, String> {
    use linework_search::sweep;
    if !Path::new(target).is_dir() {
        return Ok(show_file(part, json, &ShowSource::new(target, &code(target)?), name, owner));
    }
    // Only files holding the name as a whole word are parsed.
    let query = sweep::Query::new(name, true, false, true)?;
    let folder = target.trim_end_matches(['/', '\\']);
    let format = |path: &str, bytes: &[u8], _: &[sweep::LineHit], out: &mut Vec<u8>| -> u64 {
        let Ok(text) = std::str::from_utf8(bytes) else { return 0 };
        let mut file = Vec::new();
        let count = show_file(&mut file, json, &ShowSource::new(&format!("{folder}/{path}"), text), name, owner);
        out.extend_from_slice(&file);
        count
    };
    let gathered = sweep::tree_with(Path::new(target), walk, &query, &format).map_err(io)?;
    let mut shown = 0;
    for (_, file) in sweep::in_order(&gathered) {
        if shown > 0 && !json {
            part.extend_from_slice(b"--\n");
        }
        shown += 1;
        part.extend_from_slice(file);
    }
    Ok(shown)
}

/// How many of the lines that name a name are printed when nothing defines it.
const MENTIONS: usize = 20;

/// For a name nothing in `targets` defines (a constant, a field, a name in another language): the lines that hold
/// it as a whole word, so that the call is not wasted and the next one can ask for the right lines. Returns whether
/// there were any.
fn mentions(name: &str, targets: &[String], source: Option<&ShowSource<'_>>, walk: linework_search::walk::Options<'_>, part: &mut Vec<u8>) -> Result<bool, String> {
    use linework_search::sweep;
    let query = sweep::Query::new(name, true, false, true)?;
    let line = |path: &str, bytes: &[u8], hit: &sweep::LineHit, out: &mut Vec<u8>| {
        out.extend_from_slice(format!("{path}:{}:", hit.number).as_bytes());
        out.extend_from_slice(&bytes[hit.start..hit.end]);
        out.push(b'\n');
    };
    let mut found = Vec::new();
    for target in targets {
        if let Some(source) = source {
            let bytes = source.text.as_bytes();
            sweep::matching_lines(&query, bytes, true, |hit| line(target, bytes, &hit, &mut found));
        } else if Path::new(target).is_dir() {
            let folder = target.trim_end_matches(['/', '\\']);
            let format = |path: &str, bytes: &[u8], hits: &[sweep::LineHit], out: &mut Vec<u8>| -> u64 {
                hits.iter().for_each(|hit| line(&format!("{folder}/{path}"), bytes, hit, out));
                hits.len() as u64
            };
            let gathered = sweep::tree_with(Path::new(target), walk, &query, &format).map_err(io)?;
            sweep::in_order(&gathered).iter().for_each(|(_, file)| found.extend_from_slice(file));
        } else {
            // Decoded as the definitions were (UTF-16 by its mark); any other file as its bytes, as lw find reads it.
            let bytes = match code(target) {
                Ok(text) => text.into_bytes(),
                Err(_) => std::fs::read(target).map_err(|e| format!("{target}: {e}"))?,
            };
            sweep::matching_lines(&query, &bytes, true, |hit| line(target, &bytes, &hit, &mut found));
        }
    }
    let lines: Vec<&[u8]> = found.split_inclusive(|byte| *byte == b'\n').collect();
    let places = targets.join(" ");
    if lines.is_empty() {
        part.extend_from_slice(format!("{name}: not found in {places}\n").as_bytes());
        return Ok(false);
    }
    part.extend_from_slice(format!("{name}: no definition found; the lines that name it:\n").as_bytes());
    lines.iter().take(MENTIONS).for_each(|line| part.extend_from_slice(line));
    if lines.len() > MENTIONS {
        part.extend_from_slice(format!("... and {} more lines (lw find -w {name} {places})\n", lines.len() - MENTIONS).as_bytes());
    }
    Ok(true)
}

/// `lw show NAME... PATH...`: each definition of each name, whole.
pub fn show(s: &Settings, names: &[String], targets: &[String], walk: linework_search::walk::Options<'_>, out: &mut dyn Write) -> Result<i32, String> {
    // Keep at most one explicit file alive. Folder workers and multi-file
    // requests still release each file as they go.
    let text;
    let single = match targets {
        [path] if !Path::new(path).is_dir() => {
            text = code(path)?;
            Some(ShowSource::new(path, &text))
        }
        _ => None,
    };
    let (status, notice) = render(s.json, s.budget, names, targets, walk, single.as_ref(), out)?;
    if let Some(message) = notice { crate::note(message); }
    Ok(status)
}

impl ShowSource<'_> {
    /// The MCP text of one independent request on this immutable snapshot.
    pub(crate) fn request(&self, names: &[String], limit: usize) -> Result<String, String> {
        let mut bytes = Vec::new();
        let targets = [self.path.to_owned()];
        let (status, notice) = render(false, Some(limit), names, &targets, Default::default(), Some(self), &mut bytes)?;
        let mut text = String::from_utf8_lossy(&bytes).into_owned();
        if text.is_empty() && status == 1 { text.push_str("Nothing matched."); }
        if let Some(message) = notice {
            if !text.is_empty() && !text.ends_with('\n') { text.push('\n'); }
            text.push_str(&message);
            text.push('\n');
        }
        Ok(text)
    }
}

fn render(json: bool, limit: Option<usize>, names: &[String], targets: &[String], walk: linework_search::walk::Options<'_>, single: Option<&ShowSource<'_>>, mut out: &mut dyn Write) -> Result<(i32, Option<String>), String> {
    let mut budget = report::Budget::new(limit);
    // One name's definitions in every target, in the order the targets were given.
    let across = |name: &str, owner: Option<&str>, part: &mut Vec<u8>| -> Result<u64, String> {
        if let Some(source) = single {
            return Ok(show_file(part, json, source, name, owner));
        }
        let mut shown = 0;
        for target in targets {
            let mut one = Vec::new();
            let count = show_name(json, name, owner, target, walk, &mut one)?;
            if count > 0 && shown > 0 && !json {
                part.extend_from_slice(b"--\n");
            }
            part.extend_from_slice(&one);
            shown += count;
        }
        Ok(shown)
    };
    // Whether any name was answered with a definition or with lines that hold it.
    let (mut answered, mut printed) = (false, false);
    for name in names {
        let mut part = Vec::new();
        // The name as written first: some languages have names with a dot or colons in them.
        let mut shown = across(name, None, &mut part)?;
        let (owner, bare) = qualified(name).map_or((None, name.as_str()), |(owner, bare)| (Some(owner), bare));
        if shown == 0 && owner.is_some() {
            shown = across(bare, owner, &mut part)?;
            // No definition sits inside the owner anywhere (or the outline cannot see the owner, as with a Rust
            // impl block): every definition of the name, said to be that.
            if shown == 0 {
                let mut every = Vec::new();
                shown = across(bare, None, &mut every)?;
                if shown > 0 && !json {
                    part.extend_from_slice(format!("{name}: no {bare} found inside {}; every definition of {bare}:\n", owner.unwrap_or_default()).as_bytes());
                }
                part.extend_from_slice(&every);
            }
        }
        answered |= shown > 0;
        if shown == 0 && !json {
            answered |= mentions(bare, targets, single, walk, &mut part)?;
        }
        if part.is_empty() {
            continue;
        }
        if printed && !json {
            budget.write(&mut out, b"--\n").map_err(io)?;
        }
        printed = true;
        if !budget.write(&mut out, &part).map_err(io)? {
            break;
        }
    }
    let notice = budget.cut.then(|| format!("lw: output cut at {} bytes (--budget)", budget.written));
    Ok((i32::from(!answered), notice))
}

/// The words after `lw show` as names and paths. The last word is a path; so is each word before it that is a
/// file or folder that exists, as long as a name is left.
pub fn names_and_paths(words: &[String]) -> (&[String], &[String]) {
    let mut names = words.len() - 1;
    while names > 1 && Path::new(&words[names - 1]).exists() {
        names -= 1;
    }
    words.split_at(names)
}

/// One run of lines asked of `lw lines`: first and last, counted from 1; `None` for the last means to the end.
type Span = (u64, Option<u64>);

/// `12`, `12-40` or `12-` as a run of lines.
fn span(word: &str) -> Option<Span> {
    let (from, to) = match word.split_once('-') {
        Some((from, to)) => (from, Some(to)),
        None => (word, None),
    };
    let first: u64 = from.parse().ok().filter(|n| *n > 0)?;
    match to {
        None => Some((first, Some(first))),
        Some("") => Some((first, None)),
        Some(to) => to.parse().ok().filter(|last| *last >= first).map(|last| (first, Some(last))),
    }
}

/// Writes the text between two places, as far as the budget allows.
fn copy(doc: &Document, mut from: u64, to: u64, budget: &mut report::Budget, mut out: &mut dyn Write, block: &mut [u8]) -> std::io::Result<()> {
    while from < to {
        let n = (to - from).min(block.len() as u64) as usize;
        doc.read_into(from, &mut block[..n])?;
        if !budget.write(&mut out, &block[..n])? {
            break;
        }
        from += n as u64;
    }
    Ok(())
}

/// Offsets after complete CR, LF and CRLF breaks. Keep a trailing CR for the
/// next read if it might be the first byte of a CRLF.
fn breaks(bytes: &[u8]) -> impl Iterator<Item = usize> + '_ {
    memchr::memchr2_iter(b'\n', b'\r', bytes)
        .filter(|&at| bytes[at] == b'\n' || bytes.get(at + 1) != Some(&b'\n'))
        .map(|at| at + 1)
}

/// Try the already cached first page, then at most one buffer. A short
/// read near the start of a large file needs neither an index nor a thread.
/// Bound the temporary offset list even for files made entirely of newlines.
fn early_lines(doc: &Document, last: u64, block: &mut [u8]) -> std::io::Result<Option<Vec<u64>>> {
    const FIRST: usize = (64 << 10) - 1;
    if last == 0 || last > FIRST as u64 || doc.indexing_complete() {
        return Ok(None);
    }
    let size = doc.len().min(block.len() as u64) as usize;
    let mut starts = vec![0];
    let mut read = 0;
    for end in [size.min(FIRST), size] {
        if read == end {
            break;
        }
        doc.read_into(read as u64, &mut block[read..end])?;
        // Leave an ambiguous CR for the next read, including at the page seam.
        let safe = end - usize::from(block[end - 1] == b'\r');
        let need = last as usize + 1 - starts.len();
        starts.extend(breaks(&block[read..safe]).take(need).map(|at| (read + at) as u64));
        if starts.len() == last as usize + 1 {
            return Ok(Some(starts));
        }
        read = safe;
    }
    Ok(None)
}

/// Read a contiguous run once. The budget applies to a complete numbered
/// line, even when that line crosses several reads.
fn numbered_run(
    doc: &Document, range: std::ops::Range<u64>, mut number: u64, mut out: &mut dyn Write,
    budget: &mut report::Budget, limit: Option<usize>, block: &mut [u8],
) -> std::io::Result<()> {
    let mut pos = range.start;
    let mut line = Vec::new();
    while pos < range.end {
        let mut n = (range.end - pos).min(block.len() as u64) as usize;
        doc.read_into(pos, &mut block[..n])?;
        if pos + (n as u64) < range.end && block[n - 1] == b'\r' {
            n -= 1;
        }
        pos += n as u64;
        let mut start = 0;
        for end in breaks(&block[..n]).chain(std::iter::once(n)) {
            if start == end {
                break;
            }
            if line.is_empty() {
                write!(line, "{number}:")?;
            }
            line.extend_from_slice(&block[start..end]);
            start = end;
            if !line.ends_with(b"\n") && !line.ends_with(b"\r") {
                if pos < range.end {
                    if limit.is_some_and(|max| line.len() > max.saturating_sub(budget.written)) {
                        budget.cut = true;
                        return Ok(());
                    }
                    continue;
                }
                line.push(b'\n');
            }
            if !budget.write(&mut out, &line)? {
                return Ok(());
            }
            line.clear();
            number += 1;
        }
    }
    Ok(())
}

/// Waits until the lines are counted as far as line `furthest`, or to the end of the text when it has fewer or none
/// is named. A count that is already past the middle of the text is waited for to its end: a finished count of a
/// large file is kept for the next call, and an unfinished one is lost.
fn counted_to(doc: &Document, furthest: Option<u64>) -> std::io::Result<()> {
    let enough = || {
        let counted = doc.indexed_bytes();
        counted == doc.len() || (counted < doc.len() / 2 && furthest.is_some_and(|line| doc.line_of(counted) >= line))
    };
    // The first lines are counted within microseconds of opening, less than the shortest sleep.
    let mut turns = 0;
    while !enough() {
        if let Some(error) = doc.index_error() {
            return Err(std::io::Error::other(error));
        }
        turns += 1;
        if turns < 2000 { std::thread::yield_now() } else { std::thread::sleep(std::time::Duration::from_millis(1)) }
    }
    Ok(())
}

/// Where the last `count` lines start, found by reading back from the end of the text. A line ends as the line index
/// has it (CR, LF or CRLF), and a text that ends with a line break has no line after it.
fn tail_start(doc: &Document, count: u64) -> std::io::Result<u64> {
    let len = doc.len();
    if count == 0 {
        return Ok(len);
    }
    // A few lines are in the last 64 KiB. Many lines are read in larger steps, which a drive reads faster going back.
    let mut block = vec![0; 4 << 20];
    let (mut at, mut found, mut step) = (len, 0, 1 << 16);
    // The byte that follows the block being read, to tell a CR that is half of CRLF.
    let mut after = None;
    while at > 0 {
        let n = at.min(step) as usize;
        step = (step * 4).min(block.len() as u64);
        at -= n as u64;
        doc.read_into(at, &mut block[..n])?;
        for i in memchr::memrchr2_iter(b'\n', b'\r', &block[..n]) {
            let start = at + i as u64 + 1;
            let next = block[..n].get(i + 1).copied().or(after);
            if start == len || (block[i] == b'\r' && next == Some(b'\n')) {
                continue;
            }
            found += 1;
            if found == count {
                return Ok(start);
            }
        }
        after = Some(block[0]);
    }
    Ok(0)
}

/// `lw lines`: files, each followed by the runs of lines wanted of it.
pub fn lines(s: &Settings, words: &[String], mut out: &mut dyn Write) -> Result<i32, String> {
    // FILE FROM TO, the first form lw had, is one run.
    let old_form = matches!(words, [_, from, to] if from.parse::<u64>().is_ok() && to.parse::<u64>().is_ok());
    let mut asked: Vec<(&String, Vec<Span>)> = Vec::new();
    if old_form {
        let (first, last): (u64, u64) = (words[1].parse().unwrap_or(0), words[2].parse().unwrap_or(0));
        if first == 0 || last < first {
            return Err("lines are counted from 1, and TO must not be before FROM".into());
        }
        asked.push((&words[0], vec![(first, Some(last))]));
    } else {
        for word in words {
            match (span(word), asked.last_mut()) {
                (Some(run), Some(file)) => file.1.push(run),
                // A word that is not a run of lines is a file; so is a number where no file has been named.
                _ => asked.push((word, Vec::new())),
            }
        }
    }
    if asked.is_empty() {
        return Err("lw lines FILE FROM [TO], or FILE with runs such as 10-40 120-160; see lw help lines".into());
    }
    // Every word is settled and every file opened before anything is printed: a mistyped run such as 40-10 or 0
    // is not a file to look for, and would otherwise leave the file before it printed whole ahead of the error.
    for (word, _) in &asked {
        let run_like = word.bytes().any(|b| b.is_ascii_digit()) && word.bytes().all(|b| b.is_ascii_digit() || b == b'-');
        if run_like && !Path::new(word.as_str()).exists() {
            return Err(format!("{word} is not a run of lines: a run is FROM-TO, FROM- or one line number, counted from 1, with TO not before FROM"));
        }
    }
    let docs = asked.iter().map(|(path, _)| Document::open_deferred(Path::new(path.as_str())).map_err(|e| format!("{path}: {e}"))).collect::<Result<Vec<_>, _>>()?;
    let numbered = s.line_number == Some(true);
    let several = asked.len() > 1;
    let mut budget = report::Budget::new(s.budget);
    let mut printed = false;
    let mut block = vec![0; 1 << 20];
    for (index, ((path, runs), doc)) in asked.iter().zip(&docs).enumerate() {
        // Even a budget smaller than the first header still needs the
        // normal exit status: was there a line in any requested run?
        if budget.cut && printed {
            break;
        }
        if several {
            let head = format!("{}==> {path} <==\n", if index > 0 { "\n" } else { "" });
            budget.write(&mut out, head.as_bytes()).map_err(io)?;
        }
        if let (Some(count), true, false) = (s.last, runs.is_empty(), numbered) {
            // The last lines alone are found from the end: nothing before them is read or counted.
            let from = tail_start(&doc, count).map_err(io)?;
            printed |= from < doc.len();
            copy(&doc, from, doc.len(), &mut budget, &mut out, &mut block).map_err(io)?;
            continue;
        }
        // A sequential read from the start needs no index, even with -n.
        if s.last.is_none() && (runs.is_empty() || runs.as_slice() == [(1, None)]) {
            printed |= !doc.is_empty();
            if numbered {
                numbered_run(doc, 0..doc.len(), 1, out, &mut budget, s.budget, &mut block).map_err(io)?;
            } else {
                copy(doc, 0, doc.len(), &mut budget, out, &mut block).map_err(io)?;
            }
            continue;
        }
        // Runs that all name their last line need the lines counted only as far as the furthest of them.
        let furthest = runs.iter().map(|run| run.1).try_fold(0, |most, last| last.map(|last| most.max(last)));
        let furthest = furthest.filter(|_| s.last.is_none() && !runs.is_empty());
        let prefix = match furthest {
            Some(last) => early_lines(doc, last, &mut block).map_err(io)?,
            None => None,
        };
        if prefix.is_none() && !doc.indexing_complete() {
            doc.start_read_only_index().map_err(io)?;
            counted_to(doc, furthest).map_err(io)?;
        }
        let total = if let Some(starts) = &prefix {
            (starts.len() - 1) as u64
        } else if doc.indexing_complete() {
            let total = doc.line_count();
            // A text that ends with a line break has no line after it.
            if total > 0 && doc.line_start(total - 1) == doc.len() { total - 1 } else { total }
        } else {
            doc.line_of(doc.indexed_bytes())
        };
        let mut runs: Vec<Span> = runs.clone();
        match s.last {
            Some(0) if runs.is_empty() => continue,
            Some(0) | None => {}
            Some(last) => runs.push((total.saturating_sub(last - 1).max(1), None)),
        }
        if runs.is_empty() {
            runs.push((1, None));
        }
        for (at, &(first, last)) in runs.iter().enumerate() {
            if first > total {
                continue;
            }
            let last = last.map_or(total, |last| last.min(total));
            printed = true;
            if budget.cut || (at > 0 && !budget.write(&mut out, b"--\n").map_err(io)?) {
                break;
            }
            let (from, to) = match &prefix {
                Some(starts) => (starts[first as usize - 1], starts[last as usize]),
                None => (doc.line_start(first - 1), if last < doc.line_count() { doc.line_start(last) } else { doc.len() }),
            };
            if numbered {
                numbered_run(doc, from..to, first, out, &mut budget, s.budget, &mut block).map_err(io)?;
            } else {
                copy(doc, from, to, &mut budget, out, &mut block).map_err(io)?;
            }
        }
    }
    if budget.cut {
        crate::note(format!("lw: output cut at {} bytes (--budget)", budget.written));
    }
    Ok(i32::from(!printed))
}

#[cfg(test)]
mod tests {
    #[test]
    fn definition_lookup_agrees_with_separate_name_and_scope_queries() {
        use linework_project::{places, scope_chains, FileDefinitions};
        use std::path::Path;
        for (path, text, name) in [
            ("file.rs", "struct A;\nimpl A { fn go(&self) {} }\nfn go() { /* go */ }", "go"),
            ("file.py", "class A:\n    def go(self):\n        return 'go'\n", "go"),
            ("file.cpp", "int Thing::go() {\n return 1;\n}\n", "go"),
            ("file.md", "## First\ntext\n## First\n", "First"),
            ("file.ps1", "  function Do-Work { }\nDo-Work\n", "Do-Work"),
            ("file.ts", "export function go() {}\nconst f = () => go();", "go"),
            ("file.rs", "fn before() {} fn after() {}", "after"),
            ("file.rs", "fn hello() { let _ = \"go\"; }", "go"),
        ] {
            let path = Path::new(path);
            let defs: Vec<_> = places(path, text, name).into_iter().filter(|p| p.definition.is_some()).collect();
            let offsets: Vec<_> = defs.iter().map(|p| p.offset).collect();
            let expected: Vec<_> = defs.into_iter().zip(scope_chains(path, text, &offsets)).collect();
            let table = FileDefinitions::new(path, text);
            assert_eq!(table.named(name), expected, "{path:?} {name}");
            assert!(table.named("definitely_missing").is_empty());
        }
    }

    /// What each of the three commands prints for a small file whose every line is known.
    #[test]
    fn outline_show_and_lines_print_what_the_file_holds() {
        let dir = std::env::temp_dir().join(format!("lw-read-test-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let (code, notes) = (dir.join("shapes.rs"), dir.join("notes.txt"));
        let text = "struct Circle {\n    r: f64,\n}\n\nimpl Circle {\n    fn area(&self) -> f64 {\n        3.14 * self.r * self.r\n    }\n}\n\nfn main() {\n    println!(\"{}\", Circle { r: 1.0 }.area());\n}\n";
        std::fs::write(&code, text).unwrap();
        std::fs::write(&notes, "one\ntwo\nthree\nfour\nfive").unwrap();
        let (code, notes) = (code.to_str().unwrap().to_owned(), notes.to_str().unwrap().to_owned());
        let run = |words: &[&str]| {
            let mut out = Vec::new();
            let code = crate::execute(words.iter().map(|w| w.to_string()).collect(), &mut out).unwrap();
            (code, String::from_utf8(out).unwrap())
        };
        let header = format!("{code}: 13 lines\n");
        assert_eq!(run(&["outline", "--budget", &header.len().to_string(), &code]), (0, header));
        let json = run(&["outline", "--json", &code]).1;
        let first = json.split_inclusive('\n').next().unwrap();
        assert_eq!(run(&["outline", "--json", "--budget", &(first.len() + 1).to_string(), &code]).1, first);
        // The struct, the method in the impl block (which the outline does not name) and the function.
        assert_eq!(run(&["outline", &code]), (0, format!("{code}: 13 lines\n  1-3  class Circle\n  6-8  method area\n11-13  function main\n")));
        assert_eq!(run(&["show", "area", &code]), (0, format!("{code}:6-8  method area\n6:    fn area(&self) -> f64 {{\n7:        3.14 * self.r * self.r\n8:    }}\n")));
        assert_eq!(run(&["show", "nowhere", &code]), (1, format!("nowhere: not found in {code}\n")));
        // Several names in one call; a name that nothing defines gives the lines that hold it.
        assert_eq!(
            run(&["show", "main", "r", "area", &code]),
            (0, format!("{code}:11-13  function main\n11:fn main() {{\n12:    println!(\"{{}}\", Circle {{ r: 1.0 }}.area());\n13:}}\n--\nr: no definition found; the lines that name it:\n{code}:2:    r: f64,\n{code}:7:        3.14 * self.r * self.r\n{code}:12:    println!(\"{{}}\", Circle {{ r: 1.0 }}.area());\n--\n{code}:6-8  method area\n6:    fn area(&self) -> f64 {{\n7:        3.14 * self.r * self.r\n8:    }}\n"))
        );
        // A name written with its owner, as code writes it. Rust's impl blocks are not in the outline, so the owner
        // cannot narrow there and every definition is shown, said to be that; in Python it picks the right class's
        // method of two, across files too.
        let (code_all, every) = run(&["show", "area", &code]);
        assert_eq!(run(&["show", "Circle::area", &code]), (code_all, format!("Circle::area: no area found inside Circle; every definition of area:\n{every}")));
        let python = dir.join("jobs.py");
        std::fs::write(&python, "class A:\n    def run(self):\n        return 1\n\nclass B:\n    def run(self):\n        return 2\n").unwrap();
        let python = python.to_str().unwrap().to_owned();
        assert_eq!(run(&["show", "B.run", &python]), (0, format!("{python}:6-7  function run\n6:    def run(self):\n7:        return 2\n")));
        assert_eq!(run(&["show", "run", &python]).1.matches("function run").count(), 2);
        let other = dir.join("other.py");
        std::fs::write(&other, "class C:\n    def run(self):\n        return 3\n").unwrap();
        let other = other.to_str().unwrap().to_owned();
        assert_eq!(run(&["show", "C.run", &python, &other]), (0, format!("{other}:2-3  function run\n2:    def run(self):\n3:        return 3\n")));
        // C++: a method defined outside its class belongs to the owner written before it, and spans its body.
        std::fs::create_dir_all(dir.join("cpp")).unwrap();
        let (header, source) = (dir.join("cpp").join("shapes.h"), dir.join("cpp").join("shapes.cpp"));
        std::fs::write(&header, "class Circle {\n  double area();\n};\nclass Square {\n  double area() { return 1; }\n};\n").unwrap();
        std::fs::write(&source, "double Circle::area() {\n  return 3.14;\n}\n").unwrap();
        let (header, source) = (header.to_str().unwrap().to_owned(), source.to_str().unwrap().to_owned());
        assert_eq!(
            run(&["show", "Circle::area", &header, &source]),
            (0, format!("{header}:2-2  function area\n2:  double area();\n--\n{source}:1-3  method area\n1:double Circle::area() {{\n2:  return 3.14;\n3:}}\n"))
        );
        // Names given with -e: every other word is a path, even one that names an existing file.
        let named = run(&["show", "-e", "run", "-e", &python, &other]);
        assert!(named.1.contains("function run") && named.1.contains(&format!(": not found in {other}")), "{named:?}");
        // Several files after the names: each name is looked for in every one of them.
        assert_eq!(
            run(&["show", "run", "main", &python, &code]),
            (0, format!("{python}:2-3  function run\n2:    def run(self):\n3:        return 1\n--\n{python}:6-7  function run\n6:    def run(self):\n7:        return 2\n--\n{code}:11-13  function main\n11:fn main() {{\n12:    println!(\"{{}}\", Circle {{ r: 1.0 }}.area());\n13:}}\n"))
        );
        assert_eq!(run(&["show", "nowhere", &python, &code]), (1, format!("nowhere: not found in {python} {code}\n")));
        // In a folder the path is the folder as given, then a slash and the path within it, as lw find writes it.
        let within = format!("{}/shapes.rs", dir.to_str().unwrap());
        assert_eq!(run(&["show", "-t", "rust", "area", dir.to_str().unwrap()]).1, format!("{within}:6-8  method area\n6:    fn area(&self) -> f64 {{\n7:        3.14 * self.r * self.r\n8:    }}\n"));
        assert_eq!(run(&["lines", &notes, "2", "3"]), (0, "two\nthree\n".to_owned()));
        assert_eq!(run(&["lines", "-n", &notes, "1-2", "4-"]), (0, "1:one\n2:two\n--\n4:four\n5:five\n".to_owned()));
        assert_eq!(run(&["lines", "--last", "2", &notes]), (0, "four\nfive".to_owned()));
        // A mistyped run is an error before anything is printed, and a time span takes no runs.
        let fails = |words: &[&str]| {
            let mut out = Vec::new();
            let result = crate::execute(words.iter().map(|w| w.to_string()).collect(), &mut out);
            (result.is_err(), out.is_empty())
        };
        assert_eq!(fails(&["lines", &notes, "4-2"]), (true, true));
        assert_eq!(fails(&["lines", &notes, "0"]), (true, true));
        assert_eq!(fails(&["lines", &notes, "1-2", "missing.txt", "1"]), (true, true));
        assert_eq!(fails(&["lines", "--since", "10:00", &notes, "1-2"]), (true, true));
        assert_eq!(fails(&["lines", "--since", "10:00", "--last", "2", &notes]), (true, true));
        assert_eq!(run(&["lines", &notes, "2", &code, "11-11"]), (0, format!("==> {notes} <==\ntwo\n\n==> {code} <==\nfn main() {{\n")));
        assert_eq!(run(&["lines", &notes, "9"]).0, 1);
        assert_eq!(run(&["lines", "--budget", "0", &notes, "99-99", &code, "1-2"]), (0, String::new()));
        assert_eq!(run(&["lines", "--budget", "0", &notes, "99-99", &code, "99-99"]), (1, String::new()));
        // The last lines, found from the end: with a line break at the end and without, CRLF, a lone CR, more
        // lines asked for than there are, and a file longer than one block read.
        let ends = dir.join("ends.txt");
        let last = |text: &[u8], count: &str| {
            std::fs::write(&ends, text).unwrap();
            run(&["lines", "--last", count, ends.to_str().unwrap()])
        };
        assert_eq!(last(b"one\ntwo\nthree\n", "2"), (0, "two\nthree\n".to_owned()));
        assert_eq!(last(b"one\r\ntwo\r\nthree\r\n", "2"), (0, "two\r\nthree\r\n".to_owned()));
        assert_eq!(last(b"one\rtwo\rthree", "2"), (0, "two\rthree".to_owned()));
        assert_eq!(last(b"one\ntwo\n", "9"), (0, "one\ntwo\n".to_owned()));
        assert_eq!(last(b"one\ntwo\n", "0").0, 1);
        assert_eq!(last(b"", "3").0, 1);
        let long: String = (1..=30_000).map(|n| format!("line {n}\r\n")).collect();
        let tail: String = (29_001..=30_000).map(|n| format!("line {n}\r\n")).collect();
        assert_eq!(last(long.as_bytes(), "1000"), (0, tail));
        assert_eq!(run(&["lines", "-n", "--last", "2", ends.to_str().unwrap()]), (0, "29999:line 29999\r\n30000:line 30000\r\n".to_owned()));
        // Keep CRLF together even when the CR is the last byte of a read.
        let boundary = "x".repeat((1 << 20) - 1);
        std::fs::write(&ends, format!("{boundary}\r\nb\rc\n\nend")).unwrap();
        assert_eq!(run(&["lines", "-n", ends.to_str().unwrap()]), (0, format!("1:{boundary}\r\n2:b\r3:c\n4:\n5:end\n")));
        assert_eq!(run(&["lines", "-n", "--budget", "4", ends.to_str().unwrap(), "2-5"]), (0, "2:b\r".into()));
        assert_eq!(run(&["lines", "-n", "--budget", "128", ends.to_str().unwrap()]), (0, String::new()));
        // Grow past the in-memory threshold. A short bounded read should
        // leave indexing deferred. The last CR in the prefix is ambiguous.
        let mut file = std::fs::File::create(&ends).unwrap();
        use std::io::Write;
        file.write_all(b"a\r\nb\rc\n").unwrap();
        file.write_all(&vec![b'x'; 65535 - 8]).unwrap();
        file.write_all(b"\r\nlast\n").unwrap();
        file.set_len(25 << 20).unwrap();
        drop(file);
        assert!(super::code(ends.to_str().unwrap()).unwrap_err().contains("over the 4 MiB"));
        let doc = super::Document::open_deferred(&ends).unwrap();
        let mut page = vec![0; 65535];
        assert_eq!(super::early_lines(&doc, 3, &mut page).unwrap(), Some(vec![0, 3, 5, 7]));
        assert!(super::early_lines(&doc, 4, &mut page).unwrap().is_none());
        page.resize(1 << 20, 0);
        assert_eq!(super::early_lines(&doc, 5, &mut page).unwrap(), Some(vec![0, 3, 5, 7, 65536, 65541]));
        assert_eq!(doc.indexed_bytes(), 0);
        drop(doc);
        assert_eq!(run(&["lines", "-n", ends.to_str().unwrap(), "2-3", "1-1"]), (0, "2:b\r3:c\n--\n1:a\r\n".into()));
        assert_eq!(run(&["lines", ends.to_str().unwrap(), "5-5"]), (0, "last\n".into()));
        std::fs::remove_dir_all(&dir).unwrap();
    }
}
