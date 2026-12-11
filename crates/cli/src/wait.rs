//! `lw wait`: returns the moment something happens, so a script or an agent
//! need not sleep and look again. The conditions are a file or folder that
//! changes, a new line in a log (one matching a pattern, or any), and a
//! process that ends, named by id or by program; the first one met ends the
//! wait.
//!
//! A folder's changes come from the system's change notices
//! (ReadDirectoryChangesW) and process ends from the processes' own handles,
//! so a wait on those costs nothing while it waits. Logs and files are looked
//! at every 100 ms through a handle opened for that look and closed after it:
//! the size a fresh handle reports is always current, while the notice for a
//! file its writer keeps open can come late, and a file watched that way
//! leaves its folders free to be renamed.
use linework_storage::Document;
use regex::bytes::Regex;
use std::{
    collections::VecDeque,
    fs::{File, OpenOptions},
    io::{self, Read, Seek, SeekFrom, Write},
    os::windows::{ffi::OsStrExt, fs::OpenOptionsExt, io::AsRawHandle},
    path::{Path, PathBuf},
    sync::atomic::{AtomicBool, Ordering},
    time::{Duration, Instant},
};
use windows_sys::Win32::{
    Foundation::{CloseHandle, GetLastError, ERROR_INVALID_PARAMETER, HANDLE, INVALID_HANDLE_VALUE, WAIT_OBJECT_0},
    Storage::FileSystem::{
        CreateFileW, GetFileInformationByHandle, ReadDirectoryChangesW, BY_HANDLE_FILE_INFORMATION, FILE_ACTION_ADDED, FILE_ACTION_MODIFIED, FILE_ACTION_REMOVED,
        FILE_ACTION_RENAMED_NEW_NAME, FILE_ACTION_RENAMED_OLD_NAME, FILE_FLAG_BACKUP_SEMANTICS, FILE_FLAG_OVERLAPPED, FILE_LIST_DIRECTORY, FILE_NOTIFY_CHANGE_DIR_NAME,
        FILE_NOTIFY_CHANGE_FILE_NAME, FILE_NOTIFY_CHANGE_LAST_WRITE, FILE_NOTIFY_CHANGE_SIZE, FILE_SHARE_DELETE, FILE_SHARE_READ, FILE_SHARE_WRITE, OPEN_EXISTING,
    },
    System::{
        Diagnostics::ToolHelp::{CreateToolhelp32Snapshot, Process32FirstW, Process32NextW, PROCESSENTRY32W, TH32CS_SNAPPROCESS},
        Threading::{CreateEventW, GetExitCodeProcess, OpenProcess, ResetEvent, WaitForMultipleObjects, WaitForSingleObject, PROCESS_QUERY_LIMITED_INFORMATION, PROCESS_SYNCHRONIZE},
        IO::{CancelIoEx, GetOverlappedResult, OVERLAPPED},
    },
};

/// How often logs, files and processes that could not be opened are looked at.
const TICK: Duration = Duration::from_millis(100);
/// The most of a log read in one look; a log further behind is read on at once.
const BLOCK: u64 = 16 << 20;
/// The most of a line without a line end kept for matching; its start is dropped past this.
const LONGEST: usize = 1 << 20;
/// The bytes before the read position kept to see a log rewritten in place.
const TAIL: usize = 64;
/// The handles one call to WaitForMultipleObjects takes; others are looked at each tick.
const MOST_HANDLES: usize = 64;
const SHARE_ALL: u32 = FILE_SHARE_READ | FILE_SHARE_WRITE | FILE_SHARE_DELETE;

/// What was asked for, from the command line.
#[derive(Default)]
struct Asked {
    changes: Vec<String>,
    logs: Vec<String>,
    patterns: Vec<String>,
    pids: Vec<u32>,
    names: Vec<String>,
    from_start: bool,
    ignore_case: bool,
    fixed: bool,
    word: bool,
    timeout: Option<Duration>,
    budget: Option<usize>,
    json: bool,
}

/// The value of an option: after `=`, or the next word.
fn value(args: &[String], at: &mut usize, inline: Option<&str>, name: &str, what: &str) -> Result<String, String> {
    if let Some(v) = inline {
        return Ok(v.to_owned());
    }
    let v = args.get(*at).cloned().ok_or(format!("{name} needs {what}"))?;
    *at += 1;
    Ok(v)
}

fn read_args(args: &[String]) -> Result<Asked, String> {
    let mut a = Asked::default();
    let mut at = 0;
    while at < args.len() {
        let word = args[at].as_str();
        at += 1;
        if word == "--" {
            if let Some(extra) = args.get(at) {
                return Err(format!("lw wait takes its conditions as options, not {extra}; lw help wait explains them"));
            }
            break;
        }
        let (name, inline) = match word.split_once('=') {
            Some((name, v)) if name.starts_with("--") => (name, Some(v)),
            _ => (word, None),
        };
        match name {
            "--change" => a.changes.push(value(args, &mut at, inline, name, "a file or folder")?),
            "--log" => a.logs.push(value(args, &mut at, inline, name, "a file")?),
            "--line" | "-e" => a.patterns.push(value(args, &mut at, inline, name, "a pattern")?),
            "--name" => a.names.push(value(args, &mut at, inline, name, "a program name, such as cargo.exe")?),
            "--pid" => {
                let v = value(args, &mut at, inline, name, "a process id")?;
                a.pids.push(v.trim().parse().map_err(|_| format!("--pid takes a process id, not {v}"))?);
            }
            "--timeout" => a.timeout = Some(duration(&value(args, &mut at, inline, name, "a time, such as 90s or 5m")?)?),
            "--budget" => {
                let v = value(args, &mut at, inline, name, "a number of bytes")?;
                a.budget = Some(v.trim().parse().map_err(|_| format!("--budget takes a number of bytes, not {v}"))?);
            }
            "--from-start" => a.from_start = true,
            "--ignore-case" => a.ignore_case = true,
            "--fixed-strings" => a.fixed = true,
            "--word-regexp" => a.word = true,
            "--json" => a.json = true,
            short if short.len() > 1 && short.starts_with('-') && !short.starts_with("--") => {
                for letter in short[1..].chars() {
                    match letter {
                        'i' => a.ignore_case = true,
                        'F' => a.fixed = true,
                        'w' => a.word = true,
                        _ => return Err(format!("lw wait has no option -{letter}; lw help wait lists its options")),
                    }
                }
            }
            other if other.starts_with('-') => return Err(format!("lw wait has no option {other}; lw help wait lists its options")),
            other => return Err(format!("lw wait takes its conditions as options, not {other}: --change PATH, --log FILE, --line PATTERN, --pid ID or --name PROGRAM; lw help wait explains them")),
        }
    }
    if a.logs.is_empty() && !a.patterns.is_empty() {
        return Err("--line looks for the pattern in a log; name the log with --log FILE".into());
    }
    if a.changes.is_empty() && a.logs.is_empty() && a.pids.is_empty() && a.names.is_empty() {
        return Err("lw wait needs something to wait for: --change PATH, --log FILE (with --line PATTERN), --pid ID or --name PROGRAM; lw help wait explains them".into());
    }
    if a.logs.is_empty() && a.from_start {
        return Err("--from-start reads a log from its first line; name the log with --log FILE".into());
    }
    Ok(a)
}

/// 90, 90s, 500ms, 5m, 1.5h.
fn duration(text: &str) -> Result<Duration, String> {
    let bad = || format!("--timeout takes a time such as 90 (seconds), 500ms, 90s, 5m or 1h, not {text}");
    let t = text.trim();
    let split = t.find(|c: char| !(c.is_ascii_digit() || c == '.')).unwrap_or(t.len());
    let (number, unit) = t.split_at(split);
    let n: f64 = number.parse().map_err(|_| bad())?;
    let seconds = match unit.trim() {
        "" | "s" | "sec" => n,
        "ms" => n / 1000.0,
        "m" | "min" => n * 60.0,
        "h" => n * 3600.0,
        _ => return Err(bad()),
    };
    if !seconds.is_finite() || seconds < 0.0 || seconds > 1e9 {
        return Err(bad());
    }
    Ok(Duration::from_secs_f64(seconds))
}

/// The patterns of --line as one expression: a line matches when any of them does.
fn pattern(a: &Asked) -> Result<Option<Regex>, String> {
    if a.patterns.is_empty() {
        return Ok(None);
    }
    let parts: Vec<String> = a.patterns.iter().map(|p| format!("(?:{})", if a.fixed { regex::escape(p) } else { p.clone() })).collect();
    let mut joined = parts.join("|");
    if a.word {
        joined = format!(r"\b(?:{joined})\b");
    }
    if a.ignore_case {
        joined = format!("(?i){joined}");
    }
    Regex::new(&joined).map(Some).map_err(|e| format!("--line: {e}"))
}

fn wide(path: &Path) -> Vec<u16> {
    path.as_os_str().encode_wide().chain([0]).collect()
}

/// A file opened for reading without getting in the way of its writer, or of
/// a program that renames or deletes it.
fn open_shared(path: &Path) -> io::Result<File> {
    OpenOptions::new().read(true).share_mode(SHARE_ALL).open(path)
}

/// A file's identity (volume and index), size and last write time, from its handle.
fn identity(file: &File) -> io::Result<((u32, u64), u64, u64)> {
    let mut info: BY_HANDLE_FILE_INFORMATION = unsafe { std::mem::zeroed() };
    if unsafe { GetFileInformationByHandle(file.as_raw_handle() as HANDLE, &mut info) } == 0 {
        return Err(io::Error::last_os_error());
    }
    let index = (u64::from(info.nFileIndexHigh) << 32) | u64::from(info.nFileIndexLow);
    let size = (u64::from(info.nFileSizeHigh) << 32) | u64::from(info.nFileSizeLow);
    let written = (u64::from(info.ftLastWriteTime.dwHighDateTime) << 32) | u64::from(info.ftLastWriteTime.dwLowDateTime);
    Ok(((info.dwVolumeSerialNumber, index), size, written))
}

/// What a path is now: a file's or folder's identity, size and write time,
/// or None when nothing is there (or it cannot be opened). The handle is
/// opened without access and closed at once, so it holds nothing up.
fn path_state(path: &Path) -> Option<((u32, u64), u64, u64)> {
    let file = OpenOptions::new().access_mode(0).share_mode(SHARE_ALL).custom_flags(FILE_FLAG_BACKUP_SEMANTICS).open(path).ok()?;
    identity(&file).ok()
}

/// The system's change notices for one folder, through a read that stays pending until something changes.
struct Notices {
    folder: HANDLE,
    event: HANDLE,
    /// Boxed, and the buffer on the heap, because the system writes to both while the read is pending.
    overlapped: Box<OVERLAPPED>,
    buffer: Vec<u32>,
    pending: bool,
}

impl Notices {
    fn new(folder: &Path) -> io::Result<Self> {
        let name = wide(folder);
        let handle = unsafe { CreateFileW(name.as_ptr(), FILE_LIST_DIRECTORY, SHARE_ALL, std::ptr::null(), OPEN_EXISTING, FILE_FLAG_BACKUP_SEMANTICS | FILE_FLAG_OVERLAPPED, std::ptr::null_mut()) };
        if handle == INVALID_HANDLE_VALUE {
            return Err(io::Error::last_os_error());
        }
        let event = unsafe { CreateEventW(std::ptr::null(), 1, 0, std::ptr::null()) };
        if event.is_null() {
            let e = io::Error::last_os_error();
            unsafe { CloseHandle(handle) };
            return Err(e);
        }
        let mut overlapped: Box<OVERLAPPED> = Box::new(unsafe { std::mem::zeroed() });
        overlapped.hEvent = event;
        let mut notices = Self { folder: handle, event, overlapped, buffer: vec![0; 16 << 10], pending: false };
        notices.arm()?;
        Ok(notices)
    }

    fn arm(&mut self) -> io::Result<()> {
        unsafe { ResetEvent(self.event) };
        let filter = FILE_NOTIFY_CHANGE_FILE_NAME | FILE_NOTIFY_CHANGE_DIR_NAME | FILE_NOTIFY_CHANGE_SIZE | FILE_NOTIFY_CHANGE_LAST_WRITE;
        let size = (self.buffer.len() * 4) as u32;
        let ok = unsafe { ReadDirectoryChangesW(self.folder, self.buffer.as_mut_ptr().cast(), size, 1, filter, std::ptr::null_mut(), &mut *self.overlapped, None) };
        if ok == 0 {
            return Err(io::Error::last_os_error());
        }
        self.pending = true;
        Ok(())
    }

    /// The notices that have come, as (action, path inside the folder), and
    /// the read set up again; Ok(None) when nothing has come, Ok(Some(None))
    /// when more came than the buffer holds.
    fn take(&mut self) -> io::Result<Option<Option<Vec<(u32, String)>>>> {
        if !self.pending || unsafe { WaitForSingleObject(self.event, 0) } != WAIT_OBJECT_0 {
            return Ok(None);
        }
        let mut n = 0u32;
        let ok = unsafe { GetOverlappedResult(self.folder, &*self.overlapped, &mut n, 0) };
        self.pending = false;
        if ok == 0 {
            return Err(io::Error::last_os_error());
        }
        let bytes = unsafe { std::slice::from_raw_parts(self.buffer.as_ptr().cast::<u8>(), n as usize) };
        let mut found = Vec::new();
        // Each record: offset of the next, action, length of the name in bytes, the name in UTF-16.
        let mut at = 0usize;
        while n > 0 && at + 12 <= bytes.len() {
            let word = |i: usize| u32::from_le_bytes([bytes[i], bytes[i + 1], bytes[i + 2], bytes[i + 3]]);
            let (next, action, length) = (word(at), word(at + 4), word(at + 8) as usize);
            let end = (at + 12 + length).min(bytes.len());
            let units: Vec<u16> = bytes[at + 12..end].chunks_exact(2).map(|p| u16::from_le_bytes([p[0], p[1]])).collect();
            found.push((action, String::from_utf16_lossy(&units)));
            if next == 0 {
                break;
            }
            at += next as usize;
        }
        self.arm()?;
        Ok(Some((n > 0).then_some(found)))
    }
}

impl Drop for Notices {
    fn drop(&mut self) {
        unsafe {
            if self.pending {
                // The system must be done with the buffer before it is freed.
                CancelIoEx(self.folder, &*self.overlapped);
                let mut n = 0u32;
                GetOverlappedResult(self.folder, &*self.overlapped, &mut n, 1);
            }
            CloseHandle(self.folder);
            CloseHandle(self.event);
        }
    }
}

/// A path watched with --change: a folder through its change notices, and
/// anything else (a file, or a path with nothing there yet) by looking at it
/// each tick.
struct Watch {
    shown: String,
    path: PathBuf,
    /// What is at the path, as last seen.
    state: Option<((u32, u64), u64, u64)>,
    /// Only for a folder that existed at the start.
    notices: Option<Notices>,
}

impl Watch {
    fn new(shown: &str) -> Result<Self, String> {
        let path = PathBuf::from(shown);
        let state = path_state(&path);
        if path.is_dir() {
            let notices = Notices::new(&path).map_err(|e| format!("{shown}: {e}"))?;
            return Ok(Self { shown: shown.trim_end_matches(['/', '\\']).to_owned(), path, state, notices: Some(notices) });
        }
        if state.is_none() {
            let folder = path.parent().filter(|p| !p.as_os_str().is_empty()).unwrap_or(Path::new("."));
            if !folder.is_dir() {
                return Err(format!("{shown}: there is no folder {}", folder.display()));
            }
        }
        Ok(Self { shown: shown.to_owned(), path, state, notices: None })
    }

    /// What changed since the last look, as (kind, path); empty when nothing did.
    fn check(&mut self) -> Result<Vec<(&'static str, String)>, String> {
        let now = path_state(&self.path);
        let Some(notices) = &mut self.notices else {
            // A file (or nothing yet): what it is now against what it was.
            let kind = match (self.state, now) {
                (None, Some(_)) => Some("added"),
                (Some(_), None) => Some("removed"),
                (Some(before), Some(after)) if before != after => Some("changed"),
                _ => None,
            };
            self.state = now;
            return Ok(kind.map(|k| vec![(k, self.shown.clone())]).unwrap_or_default());
        };
        // A folder removed, or renamed away, sends no notice of its own.
        match now {
            None => return Ok(vec![("removed", self.shown.clone())]),
            Some((id, ..)) if self.state.is_some_and(|(before, ..)| before != id) => return Ok(vec![("replaced", self.shown.clone())]),
            _ => {}
        }
        let records = match notices.take() {
            Ok(records) => records,
            Err(_) if path_state(&self.path).is_none() => return Ok(vec![("removed", self.shown.clone())]),
            Err(e) => return Err(format!("{}: {e}", self.shown)),
        };
        let mut found: Vec<(&'static str, String)> = Vec::new();
        match records {
            None => {}
            Some(None) => found.push(("changed", format!("{} (more changes at once than can be listed)", self.shown))),
            Some(Some(records)) => {
                let mut renamed_from: Option<String> = None;
                for (action, name) in records {
                    let path = format!("{}/{}", self.shown, name.replace('\\', "/"));
                    match action {
                        FILE_ACTION_RENAMED_OLD_NAME => renamed_from = Some(path),
                        FILE_ACTION_RENAMED_NEW_NAME => match renamed_from.take() {
                            Some(old) => found.push(("renamed", format!("{old} -> {path}"))),
                            None => found.push(("added", path)),
                        },
                        FILE_ACTION_ADDED => found.push(("added", path)),
                        FILE_ACTION_REMOVED => found.push(("removed", path)),
                        FILE_ACTION_MODIFIED => found.push(("changed", path)),
                        _ => found.push(("changed", path)),
                    }
                }
                if let Some(old) = renamed_from {
                    found.push(("removed", old));
                }
            }
        }
        found.dedup();
        Ok(found)
    }
}

/// How a log's text is stored.
#[derive(Clone, Copy, PartialEq)]
enum Units {
    Bytes,
    /// UTF-16, little-endian or not, as Windows PowerShell 5.1 writes a log sent to a file with >.
    Wide { little: bool },
}

/// A log watched with --log: read on from where the last look ended. Line
/// ends are counted as the editor's engine and lw lines count them: a line
/// feed, a carriage return, or the two together count once each.
struct Log {
    shown: String,
    path: PathBuf,
    /// The file being read, so a log replaced by a new one (rotated) is read from its start.
    id: Option<(u32, u64)>,
    units: Units,
    offset: u64,
    /// Complete lines before `offset`.
    line: u64,
    /// The start of a line whose end has not been written yet.
    carry: Vec<u8>,
    carry_wide: Vec<u16>,
    /// Where the last read left a carriage return.
    ends: Ends,
    /// Whether the encoding is still unknown: the file is empty or holds only the start of a byte-order mark, as a log
    /// does that Windows PowerShell 5.1 has just made with > and not yet written to.
    undecided: bool,
    /// The last bytes before `offset`, to see a log rewritten in place.
    tail: Vec<u8>,
    /// Whether the last look stopped before the end.
    behind: bool,
    /// New lines kept to show when the wait ends (with --budget), and how many were dropped from the front.
    kept: VecDeque<(u64, Vec<u8>)>,
    kept_bytes: usize,
    left_out: u64,
}

impl Log {
    fn new(shown: &str, from_start: bool) -> Result<Self, String> {
        let path = PathBuf::from(shown);
        let mut log = Self {
            shown: shown.to_owned(),
            path,
            id: None,
            units: Units::Bytes,
            offset: 0,
            line: 0,
            carry: Vec::new(),
            carry_wide: Vec::new(),
            ends: Ends::default(),
            undecided: true,
            tail: Vec::new(),
            behind: false,
            kept: VecDeque::new(),
            kept_bytes: 0,
            left_out: 0,
        };
        let mut file = match open_shared(&log.path) {
            Ok(file) => file,
            // A log that does not exist yet is waited for: every line it gets is new.
            Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(log),
            Err(e) => return Err(format!("{shown}: {e}")),
        };
        let fail = |e: io::Error| format!("{shown}: {e}");
        let (id, size, _) = identity(&file).map_err(fail)?;
        log.id = Some(id);
        log.begin(&mut file);
        if !from_start {
            log.skip_to_end(&mut file, size).map_err(fail)?;
        }
        Ok(log)
    }

    /// Reads from the file's first line again: its encoding from its byte-order mark, and nothing counted yet.
    fn begin(&mut self, file: &mut File) {
        let mut head = [0u8; 3];
        let n = file.seek(SeekFrom::Start(0)).and_then(|_| read_up_to(file, &mut head)).unwrap_or(0);
        (self.units, self.offset) = match &head[..n] {
            [0xFF, 0xFE, ..] => (Units::Wide { little: true }, 2),
            [0xFE, 0xFF, ..] => (Units::Wide { little: false }, 2),
            [0xEF, 0xBB, 0xBF] => (Units::Bytes, 3),
            _ => (Units::Bytes, 0),
        };
        self.undecided = matches!(&head[..n], [] | [0xFF] | [0xFE] | [0xEF] | [0xEF, 0xBB]);
        self.line = 0;
        self.carry.clear();
        self.carry_wide.clear();
        self.ends = Ends::default();
        self.tail.clear();
    }

    /// Moves past what the log holds now, so only lines written later are new. A line not ended yet is read whole once it ends.
    fn skip_to_end(&mut self, file: &mut File, size: u64) -> io::Result<()> {
        // Plain UTF-8: the editor's engine counts the lines on every thread. It is opened deferred and counted on request, so the
        // count runs even while a search beside this wait in lw serve has turned line counting off.
        if self.units == Units::Bytes && self.offset == 0 {
            if let Ok(doc) = Document::open_deferred(&self.path) {
                if doc.len() == size && doc.encoding_name() == "UTF-8" {
                    doc.start_indexing()?;
                    crate::counted(&doc)?;
                    let last = doc.line_count() - 1;
                    // A carriage return at the very end ends a line, for the engine and here; a line feed written next belongs to it.
                    let mut end = [0u8; 1];
                    if size > 0 && doc.read_into(size - 1, &mut end).is_ok() && end[0] == b'\r' {
                        self.ends.skip_lf = true;
                    }
                    self.offset = doc.line_start(last);
                    self.line = last;
                    let from = self.offset.saturating_sub(TAIL as u64);
                    let mut tail = vec![0u8; (self.offset - from) as usize];
                    file.seek(SeekFrom::Start(from))?;
                    let n = read_up_to(file, &mut tail)?;
                    tail.truncate(n);
                    self.tail = tail;
                    return Ok(());
                }
            }
        }
        // Any other text (UTF-16, a byte-order mark, a file the engine will not open) is read through here, as new lines are.
        if self.undecided {
            return Ok(());
        }
        while self.offset < size {
            let before = self.offset;
            self.read_on(file, size)?;
            if self.offset == before {
                break;
            }
        }
        // A line ended by a carriage return is old, as the engine counts it; a line feed written next belongs to it.
        if self.ends.after_cr {
            self.ends.after_cr = false;
            self.ends.skip_lf = true;
            self.line += 1;
            self.carry.clear();
            self.carry_wide.clear();
        }
        Ok(())
    }

    /// Reads what was added since the last look: the new complete lines, numbered from 1.
    fn poll(&mut self) -> Vec<(u64, Vec<u8>)> {
        self.behind = false;
        // A log being replaced cannot be opened for a moment; that is not an error, only nothing new yet.
        let Ok(mut file) = open_shared(&self.path) else {
            if !self.path.exists() && self.id.is_some() {
                self.id = None;
                self.offset = 0;
                self.line = 0;
            }
            return Vec::new();
        };
        let Ok((id, size, _)) = identity(&file) else { return Vec::new() };
        // A new file at the path (rotated), or this one cut short or rewritten in place: what it holds is new.
        // So is a file whose encoding could not be told yet, as nothing of it has been read.
        if self.id != Some(id) || size < self.offset || !self.tail_holds(&mut file) || self.undecided {
            self.id = Some(id);
            self.begin(&mut file);
            if self.undecided {
                return Vec::new();
            }
        }
        self.read_on(&mut file, size).unwrap_or_default()
    }

    /// Whether the bytes before the read position are still what was read there.
    fn tail_holds(&self, file: &mut File) -> bool {
        if self.tail.is_empty() {
            return true;
        }
        let mut now = vec![0u8; self.tail.len()];
        let from = self.offset - self.tail.len() as u64;
        match file.seek(SeekFrom::Start(from)).and_then(|_| read_up_to(file, &mut now)) {
            Ok(n) => n == now.len() && now == self.tail,
            Err(_) => true,
        }
    }

    /// Reads on from `offset`, at most one block: the lines it completes.
    fn read_on(&mut self, file: &mut File, size: u64) -> io::Result<Vec<(u64, Vec<u8>)>> {
        let mut ended: Vec<Vec<u8>> = Vec::new();
        if size <= self.offset {
            return Ok(self.settle());
        }
        let mut block = vec![0u8; (size - self.offset).min(BLOCK) as usize];
        file.seek(SeekFrom::Start(self.offset))?;
        let mut got = read_up_to(file, &mut block)?;
        let wide = matches!(self.units, Units::Wide { .. });
        if wide {
            // Half a character is read again with the rest of it.
            got -= got % 2;
        }
        // Zeros at the end may be space a writer has set aside and not filled yet: they are read again next time, with
        // what was written into them. A longer run of zeros is taken as it is.
        let zeros = if wide { block[..got].chunks_exact(2).rev().take_while(|p| p == &[0, 0]).count() * 2 } else { block[..got].iter().rev().take_while(|&&b| b == 0).count() };
        let read_to = self.offset + got as u64;
        if zeros <= LONGEST {
            got -= zeros;
        }
        block.truncate(got);
        self.offset += got as u64;
        self.behind = got > 0 && read_to < size;
        if got == 0 {
            return Ok(self.settle());
        }
        let keep = block.len().min(TAIL);
        self.tail.extend_from_slice(&block[block.len() - keep..]);
        if self.tail.len() > TAIL {
            self.tail.drain(..self.tail.len() - TAIL);
        }
        match self.units {
            Units::Bytes => self.ends.split(block.iter().copied(), b'\n', b'\r', &mut self.carry, |line| ended.push(line)),
            Units::Wide { little } => {
                let units = block.chunks_exact(2).map(|p| if little { u16::from_le_bytes([p[0], p[1]]) } else { u16::from_be_bytes([p[0], p[1]]) });
                self.ends.split(units, 10, 13, &mut self.carry_wide, |line| ended.push(String::from_utf16_lossy(&line).into_bytes()));
            }
        }
        Ok(self.number(ended))
    }

    /// A look that read no new text: a carriage return read last ended its line, as the engine counts it, and a line feed
    /// written later belongs to it.
    fn settle(&mut self) -> Vec<(u64, Vec<u8>)> {
        let mut ended: Vec<Vec<u8>> = Vec::new();
        if self.ends.after_cr {
            match self.units {
                Units::Bytes => self.ends.settle(&mut self.carry, |line| ended.push(line)),
                Units::Wide { .. } => self.ends.settle(&mut self.carry_wide, |line| ended.push(String::from_utf16_lossy(&line).into_bytes())),
            }
        }
        self.number(ended)
    }

    fn number(&mut self, ended: Vec<Vec<u8>>) -> Vec<(u64, Vec<u8>)> {
        ended
            .into_iter()
            .map(|text| {
                self.line += 1;
                (self.line, text)
            })
            .collect()
    }

    /// Keeps a new line to show when the wait ends, dropping the oldest past `budget` bytes.
    fn keep(&mut self, number: u64, text: Vec<u8>, budget: usize) {
        self.kept_bytes += text.len() + self.shown.len() + 22;
        self.kept.push_back((number, text));
        self.keep_within(budget);
    }

    /// Drops the oldest kept lines past `budget` bytes.
    fn keep_within(&mut self, budget: usize) {
        while self.kept_bytes > budget {
            let Some((_, old)) = self.kept.pop_front() else { break };
            self.kept_bytes -= old.len() + self.shown.len() + 22;
            self.left_out += 1;
        }
    }
}

/// Splits text into lines as the engine counts them: a line feed, a carriage
/// return, or the two together end a line. A carriage return at the end of
/// what has been read is held until the next character says whether a line
/// feed follows, or until a look finds nothing new (`settle`).
#[derive(Default)]
struct Ends {
    /// The text read so far ends in a carriage return whose line is not counted yet.
    after_cr: bool,
    /// A carriage return's line has been counted: a line feed next belongs to it.
    skip_lf: bool,
}

impl Ends {
    /// `carry` holds a line not ended yet.
    fn split<T: Copy + PartialEq>(&mut self, units: impl Iterator<Item = T>, lf: T, cr: T, carry: &mut Vec<T>, mut ended: impl FnMut(Vec<T>)) {
        for unit in units {
            if std::mem::take(&mut self.skip_lf) && unit == lf {
                continue;
            }
            if self.after_cr {
                self.after_cr = false;
                ended(std::mem::take(carry));
                if unit == lf {
                    continue;
                }
            }
            if unit == lf {
                ended(std::mem::take(carry));
            } else if unit == cr {
                self.after_cr = true;
            } else {
                carry.push(unit);
            }
        }
        if carry.len() > LONGEST {
            carry.drain(..carry.len() - LONGEST);
        }
    }

    /// Counts the line a held carriage return ends.
    fn settle<T>(&mut self, carry: &mut Vec<T>, mut ended: impl FnMut(Vec<T>)) {
        if std::mem::take(&mut self.after_cr) {
            self.skip_lf = true;
            ended(std::mem::take(carry));
        }
    }
}

fn read_up_to(file: &mut File, block: &mut [u8]) -> io::Result<usize> {
    let mut got = 0;
    while got < block.len() {
        match file.read(&mut block[got..])? {
            0 => break,
            n => got += n,
        }
    }
    Ok(got)
}

/// A process named with --pid.
struct Process {
    pid: u32,
    /// Null when it could not be opened (another user's); then it is looked for in the process list.
    handle: HANDLE,
    running_at_start: bool,
}

impl Process {
    fn new(pid: u32) -> Self {
        let handle = unsafe { OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION | PROCESS_SYNCHRONIZE, 0, pid) };
        let running_at_start = !handle.is_null() || unsafe { GetLastError() } != ERROR_INVALID_PARAMETER;
        Self { pid, handle, running_at_start }
    }

    /// Whether it has ended, with its exit code when it could be read.
    fn ended(&self, look_in_list: bool) -> Option<Option<u32>> {
        if !self.running_at_start {
            return Some(None);
        }
        if self.handle.is_null() {
            // A list that could not be read says nothing either way.
            let gone = look_in_list && running_pids(|_, pid| pid == self.pid).is_some_and(|found| found.is_empty());
            return gone.then_some(None);
        }
        if unsafe { WaitForSingleObject(self.handle, 0) } != WAIT_OBJECT_0 {
            return None;
        }
        let mut code = 0u32;
        Some((unsafe { GetExitCodeProcess(self.handle, &mut code) } != 0).then_some(code))
    }
}

impl Drop for Process {
    fn drop(&mut self) {
        if !self.handle.is_null() {
            unsafe { CloseHandle(self.handle) };
        }
    }
}

/// The ids of the running processes that `keep` accepts, given each one's
/// program name in lower case; None when the list could not be read.
fn running_pids(keep: impl Fn(&str, u32) -> bool) -> Option<Vec<u32>> {
    let snapshot = unsafe { CreateToolhelp32Snapshot(TH32CS_SNAPPROCESS, 0) };
    if snapshot == INVALID_HANDLE_VALUE {
        return None;
    }
    let mut found = Vec::new();
    let mut entry: PROCESSENTRY32W = unsafe { std::mem::zeroed() };
    entry.dwSize = std::mem::size_of::<PROCESSENTRY32W>() as u32;
    let mut more = unsafe { Process32FirstW(snapshot, &mut entry) } != 0;
    let listed = more;
    while more {
        let length = entry.szExeFile.iter().position(|&c| c == 0).unwrap_or(entry.szExeFile.len());
        let name = String::from_utf16_lossy(&entry.szExeFile[..length]).to_lowercase();
        if keep(&name, entry.th32ProcessID) {
            found.push(entry.th32ProcessID);
        }
        more = unsafe { Process32NextW(snapshot, &mut entry) } != 0;
    }
    unsafe { CloseHandle(snapshot) };
    listed.then_some(found)
}

/// A program named with --name: the wait ends when no process of that name is left.
struct Program {
    shown: String,
    /// The name in lower case, as given and with .exe (System, Registry and a few others have none).
    names: [String; 2],
    /// The processes of that name found at the last look, with handles where they could be opened.
    running: Vec<HANDLE>,
    unopened: usize,
    running_at_start: bool,
    looked: bool,
}

impl Program {
    fn new(shown: &str) -> Self {
        // A path names the program by its file name.
        let lower = Path::new(shown).file_name().map_or(shown.to_owned(), |n| n.to_string_lossy().into_owned()).to_lowercase();
        let with_exe = if lower.ends_with(".exe") { lower.clone() } else { format!("{lower}.exe") };
        Self { shown: shown.to_owned(), names: [lower, with_exe], running: Vec::new(), unopened: 0, running_at_start: false, looked: false }
    }

    /// Whether none is left. The process list is read at the start, when one
    /// of the processes ends, and each second while some could not be opened.
    fn gone(&mut self, tick: u64) -> bool {
        let one_ended = self.running.iter().any(|h| unsafe { WaitForSingleObject(*h, 0) } == WAIT_OBJECT_0);
        if self.looked && !one_ended && !(self.unopened > 0 && tick % 10 == 0) {
            return false;
        }
        let me = std::process::id();
        // A list that could not be read leaves things as they were.
        let Some(pids) = running_pids(|name, pid| self.names.iter().any(|n| n == name) && pid != me) else { return false };
        self.close();
        for pid in pids {
            let handle = unsafe { OpenProcess(PROCESS_SYNCHRONIZE, 0, pid) };
            if handle.is_null() {
                if unsafe { GetLastError() } != ERROR_INVALID_PARAMETER {
                    self.unopened += 1;
                }
            } else if unsafe { WaitForSingleObject(handle, 0) } == WAIT_OBJECT_0 {
                unsafe { CloseHandle(handle) };
            } else {
                self.running.push(handle);
            }
        }
        let any = !self.running.is_empty() || self.unopened > 0;
        if !self.looked {
            self.running_at_start = any;
            self.looked = true;
        }
        !any
    }

    fn close(&mut self) {
        for h in self.running.drain(..) {
            unsafe { CloseHandle(h) };
        }
        self.unopened = 0;
    }
}

impl Drop for Program {
    fn drop(&mut self) {
        self.close();
    }
}

/// What ended the wait.
enum Met {
    Changes(Vec<(&'static str, String)>),
    Line { log: usize, number: u64, text: Vec<u8> },
    Process { pid: u32, code: Option<u32>, running_at_start: bool },
    Program { name: String, running_at_start: bool },
}

impl Met {
    fn kind(&self) -> &'static str {
        match self {
            Met::Changes(_) => "change",
            Met::Line { .. } => "line",
            Met::Process { .. } => "process",
            Met::Program { .. } => "name",
        }
    }
}

/// How lines and events are printed.
struct Printer {
    json: bool,
    /// Whether log lines carry their file's path (with more than one log).
    paths: bool,
}

impl Printer {
    /// A log line: `N-text` before the match and `N:text` for it, as ripgrep prints context and matches.
    fn line(&self, out: &mut dyn Write, log: &str, number: u64, text: &[u8], matched: bool) -> io::Result<()> {
        if self.json {
            let mut value = serde_json::json!({"path": log, "line": number, "text": String::from_utf8_lossy(text)});
            if matched {
                value["met"] = "line".into();
            }
            return writeln!(out, "{value}");
        }
        let mark = if matched { ':' } else { '-' };
        if self.paths {
            write!(out, "{log}{mark}")?;
        }
        write!(out, "{number}{mark}")?;
        out.write_all(text)?;
        out.write_all(b"\n")
    }

    /// What ended the wait; a matching line and a list of changes are cut to `budget` bytes, with a message in `err`.
    fn event(&self, out: &mut dyn Write, err: &mut dyn Write, met: &Met, logs: &[Log], budget: Option<usize>) -> io::Result<()> {
        match met {
            Met::Changes(changes) => {
                let mut written = 0;
                for (i, (kind, path)) in changes.iter().enumerate() {
                    let text = if self.json {
                        format!("{}\n", serde_json::json!({"met": "change", "change": kind, "path": path}))
                    } else {
                        format!("{kind:9}{path}\n")
                    };
                    if i > 0 && budget.is_some_and(|b| written + text.len() > b) {
                        writeln!(err, "lw: {} more changes left out (--budget)", changes.len() - i)?;
                        break;
                    }
                    written += text.len();
                    out.write_all(text.as_bytes())?;
                }
                Ok(())
            }
            Met::Line { log, number, text } => {
                let shown = match budget {
                    Some(b) if text.len() > b => {
                        writeln!(err, "lw: the matching line is {} bytes; the first {b} are shown (--budget)", text.len())?;
                        &text[..b]
                    }
                    _ => &text[..],
                };
                self.line(out, &logs[*log].shown, *number, shown, true)
            }
            Met::Process { pid, code, running_at_start } => {
                if self.json {
                    return writeln!(out, "{}", serde_json::json!({"met": "process", "pid": pid, "exit_code": code, "running_at_start": running_at_start}));
                }
                match (running_at_start, code) {
                    (false, _) => writeln!(out, "process {pid} is not running"),
                    (true, Some(code)) if *code >= 0x8000_0000 => writeln!(out, "process {pid} ended, exit code {code} (0x{code:08X})"),
                    (true, Some(code)) => writeln!(out, "process {pid} ended, exit code {code}"),
                    (true, None) => writeln!(out, "process {pid} ended"),
                }
            }
            Met::Program { name, running_at_start } => {
                if self.json {
                    return writeln!(out, "{}", serde_json::json!({"met": "name", "name": name, "running_at_start": running_at_start}));
                }
                if *running_at_start {
                    writeln!(out, "no process named {name} is left")
                } else {
                    writeln!(out, "no process named {name} is running")
                }
            }
        }
    }
}

/// What to do with new log lines.
#[derive(Clone, Copy)]
struct Lines<'a> {
    pattern: Option<&'a Regex>,
    /// Whether a log's lines can end the wait (see `run`).
    can_end: bool,
    budget: Option<usize>,
    printer: &'a Printer,
}

impl Lines<'_> {
    /// Takes one look's new lines of log `i`: the one that ends the wait, if any; the others are printed now or kept.
    fn take(&self, i: usize, log: &mut Log, lines: Vec<(u64, Vec<u8>)>, out: &mut dyn Write) -> io::Result<Option<Met>> {
        for (number, text) in lines {
            if self.can_end && self.pattern.is_none_or(|p| p.is_match(&text)) {
                return Ok(Some(Met::Line { log: i, number, text }));
            }
            match self.budget {
                Some(budget) => log.keep(number, text, budget),
                // Without a budget, new lines are printed as they come.
                None => {
                    self.printer.line(out, &log.shown, number, &text, false)?;
                    out.flush()?;
                }
            }
        }
        Ok(None)
    }
}

/// Runs `lw wait` with the words after `wait`. Messages (a timeout, lines
/// left out) go to `err`. `cancel` ends the wait early, as a client's cancel
/// request does in `lw serve`. Exit code 0 when a condition was met, 1 when
/// the time ran out or the wait was cancelled.
pub fn run(args: &[String], out: &mut dyn Write, err: &mut dyn Write, cancel: &AtomicBool) -> Result<i32, String> {
    let began = Instant::now();
    let asked = read_args(args)?;
    let pattern = pattern(&asked)?;
    // A log is itself a condition when it has a pattern, or when nothing else is waited for (then any new line ends the wait);
    // beside other conditions and without a pattern, its new lines are only shown.
    let others = !(asked.changes.is_empty() && asked.pids.is_empty() && asked.names.is_empty());
    let mut watches = asked.changes.iter().map(|c| Watch::new(c)).collect::<Result<Vec<_>, _>>()?;
    let mut logs = asked.logs.iter().map(|l| Log::new(l, asked.from_start)).collect::<Result<Vec<_>, _>>()?;
    let processes: Vec<Process> = asked.pids.iter().map(|&pid| Process::new(pid)).collect();
    let mut programs: Vec<Program> = asked.names.iter().map(|n| Program::new(n)).collect();
    let printer = Printer { json: asked.json, paths: logs.len() > 1 };
    let lines = Lines { pattern: pattern.as_ref(), can_end: pattern.is_some() || !others, budget: asked.budget, printer: &printer };
    let io = |e: io::Error| e.to_string();
    let deadline = asked.timeout.map(|t| began + t);
    let mut tick = 0u64;
    let mut cancelled = false;
    let mut met = 'wait: loop {
        for p in &processes {
            if let Some(code) = p.ended(tick % 10 == 0) {
                break 'wait Some(Met::Process { pid: p.pid, code, running_at_start: p.running_at_start });
            }
        }
        for p in &mut programs {
            if p.gone(tick) {
                break 'wait Some(Met::Program { name: p.shown.clone(), running_at_start: p.running_at_start });
            }
        }
        for w in &mut watches {
            let changes = w.check()?;
            if !changes.is_empty() {
                break 'wait Some(Met::Changes(changes));
            }
        }
        for (i, log) in logs.iter_mut().enumerate() {
            let new = log.poll();
            if let Some(met) = lines.take(i, log, new, out).map_err(io)? {
                break 'wait Some(met);
            }
        }
        if cancel.load(Ordering::Relaxed) {
            cancelled = true;
            break None;
        }
        let now = Instant::now();
        if deadline.is_some_and(|d| now >= d) {
            break None;
        }
        tick += 1;
        if logs.iter().any(|l| l.behind) {
            continue;
        }
        let wait = deadline.map_or(TICK, |d| (d - now).min(TICK));
        let mut handles: Vec<HANDLE> = watches.iter().filter_map(|w| w.notices.as_ref()).map(|n| n.event).collect();
        handles.extend(processes.iter().filter(|p| !p.handle.is_null()).map(|p| p.handle));
        handles.extend(programs.iter().flat_map(|p| p.running.iter().copied()));
        handles.truncate(MOST_HANDLES);
        if handles.is_empty() {
            std::thread::sleep(wait);
        } else {
            unsafe { WaitForMultipleObjects(handles.len() as u32, handles.as_ptr(), 0, wait.as_millis() as u32) };
        }
    };
    // The logs are read once more: lines written just before another condition was met (a build's last lines before it ends)
    // are shown, and a matching line among them came first, so it is what ended the wait; the other event is printed after it.
    let mut also = None;
    if !matches!(met, Some(Met::Line { .. })) {
        let mut reading = lines;
        for (i, log) in logs.iter_mut().enumerate() {
            loop {
                let new = log.poll();
                if let Some(line) = reading.take(i, log, new, out).map_err(io)? {
                    also = met.replace(line);
                    reading.can_end = false;
                    break;
                }
                if !log.behind {
                    break;
                }
            }
        }
    }
    // What ended the wait takes at most half the budget; the logs' kept lines share the rest.
    let mut event = Vec::new();
    for met in met.iter().chain(also.iter()) {
        printer.event(&mut event, err, met, &logs, asked.budget.map(|b| b / 2)).map_err(io)?;
    }
    if let Some(budget) = asked.budget {
        let share = budget.saturating_sub(event.len()) / logs.len().max(1);
        for log in &mut logs {
            log.keep_within(share);
        }
    }
    // The kept lines of each log, the log that matched last, then what ended the wait.
    let matched = match &met {
        Some(Met::Line { log, .. }) => Some(*log),
        _ => None,
    };
    let order = (0..logs.len()).filter(|i| Some(*i) != matched).chain(matched);
    for i in order {
        let log = &logs[i];
        for (number, text) in &log.kept {
            printer.line(out, &log.shown, *number, text, false).map_err(io)?;
        }
        if log.left_out > 0 {
            writeln!(err, "lw: {} earlier new lines of {} left out (--budget)", log.left_out, log.shown).map_err(io)?;
        }
    }
    out.write_all(&event).map_err(io)?;
    let seconds = (began.elapsed().as_secs_f64() * 1000.0).round() / 1000.0;
    if asked.json {
        let summary = serde_json::json!({"summary": {"met": met.as_ref().map(Met::kind), "timed_out": met.is_none() && !cancelled, "cancelled": cancelled, "seconds": seconds}});
        writeln!(out, "{summary}").map_err(io)?;
    }
    out.flush().map_err(io)?;
    if met.is_none() {
        if cancelled {
            writeln!(err, "lw: the wait was cancelled after {seconds} s").map_err(io)?;
        } else {
            writeln!(err, "lw: nothing happened in {seconds} s (--timeout)").map_err(io)?;
        }
        return Ok(1);
    }
    Ok(0)
}

#[cfg(test)]
mod tests {
    use super::{duration, Ends};
    use std::time::Duration;

    #[test]
    fn durations() {
        assert_eq!(duration("90").unwrap(), Duration::from_secs(90));
        assert_eq!(duration("500ms").unwrap(), Duration::from_millis(500));
        assert_eq!(duration("5m").unwrap(), Duration::from_secs(300));
        assert_eq!(duration("1.5h").unwrap(), Duration::from_secs(5400));
        assert!(duration("soon").is_err());
        assert!(duration("5x").is_err());
    }

    /// Line ends as the engine counts them, with a line end split between two reads.
    #[test]
    fn line_ends() {
        let (mut carry, mut ends, mut lines) = (Vec::new(), Ends::default(), Vec::new());
        for piece in [&b"a\rb\nc\r"[..], b"\nhalf\r", b"progress\r\n", b"50%\r"] {
            ends.split(piece.iter().copied(), b'\n', b'\r', &mut carry, |l| lines.push(String::from_utf8(l).unwrap()));
        }
        // A look that finds nothing new counts the line its last carriage return ends; a line feed after that belongs to it.
        ends.settle(&mut carry, |l| lines.push(String::from_utf8(l).unwrap()));
        ends.split(b"\nnext\n".iter().copied(), b'\n', b'\r', &mut carry, |l| lines.push(String::from_utf8(l).unwrap()));
        assert_eq!(lines, ["a", "b", "c", "half", "progress", "50%", "next"]);
        assert!(carry.is_empty() && !ends.after_cr);
    }
}
