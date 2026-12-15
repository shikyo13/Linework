//! Preview a set of literal edits on one revision per file. Save through the
//! editor's conflict checks. The journal survives a process exit between files.
use linework_project::{change::each_owned, MAX_SYMBOL_SOURCE};
use linework_storage::Document;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::{
    collections::BTreeMap,
    fs::{self, File, OpenOptions},
    io::{self, Write},
    path::{Path, PathBuf},
};

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Input {
    changes: Option<Vec<Edit>>,
    apply: Option<String>,
    undo: Option<String>,
    recover: Option<String>,
    list: Option<bool>,
}
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Edit {
    path: PathBuf,
    old: String,
    new: String,
    line: Option<usize>,
    blake3: Option<String>,
}

#[derive(Serialize, Deserialize)]
struct Patch {
    at: usize,
    line: usize,
    old: String,
    new: String,
}
#[derive(Serialize, Deserialize)]
struct Change {
    path: PathBuf,
    before: String,
    after: String,
    edits: Vec<Patch>,
}
#[derive(Serialize, Deserialize)]
struct Plan {
    nonce: u128,
    pid: u32,
    files: Vec<Change>,
}

fn err(e: impl std::fmt::Display) -> String {
    e.to_string()
}
fn checked(path: &Path) -> Result<PathBuf, String> {
    let meta = fs::symlink_metadata(path).map_err(err)?;
    if !meta.is_file() || meta.is_symlink() || meta.permissions().readonly() || meta.len() > MAX_SYMBOL_SOURCE as u64 {
        return Err("expected a writable regular file up to 4 MiB".into());
    }
    #[cfg(windows)]
    {
        use std::os::windows::{fs::MetadataExt, io::AsRawHandle};
        use windows_sys::Win32::Storage::FileSystem::{
            GetFileInformationByHandle, BY_HANDLE_FILE_INFORMATION, FILE_ATTRIBUTE_REPARSE_POINT,
        };
        if meta.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT != 0 {
            return Err("refusing a reparse point".into());
        }
        let file = File::open(path).map_err(err)?;
        // SAFETY: the borrowed File remains open for the call and info is
        // writable storage for exactly one BY_HANDLE_FILE_INFORMATION.
        let mut info: BY_HANDLE_FILE_INFORMATION = unsafe { std::mem::zeroed() };
        if unsafe { GetFileInformationByHandle(file.as_raw_handle() as _, &mut info) } == 0 {
            return Err(err(io::Error::last_os_error()));
        }
        if info.nNumberOfLinks != 1 {
            return Err("refusing a multiply linked file".into());
        }
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        if meta.nlink() != 1 {
            return Err("refusing a multiply linked file".into());
        }
    }
    fs::canonicalize(path).map_err(err)
}

fn hash(doc: &Document, bytes: &[u8]) -> String {
    let mut h = blake3::Hasher::new();
    if doc.encoding_name() == "UTF-8 BOM" {
        h.update(b"\xef\xbb\xbf");
    }
    h.update(bytes).finalize().to_hex().to_string()
}

fn snapshot(path: &Path) -> Result<(Document, String, String), String> {
    if checked(path)? != path {
        return Err("file identity changed".into());
    }
    let doc = Document::open_deferred(path).map_err(err)?;
    if doc.len() > MAX_SYMBOL_SOURCE as u64 || !matches!(doc.encoding_name(), "UTF-8" | "UTF-8 BOM") {
        return Err("guarded edits support UTF-8 up to 4 MiB".into());
    }
    let text = String::from_utf8(doc.read(0, doc.len() as usize).map_err(err)?).map_err(err)?;
    if text.contains('\0') {
        return Err("refusing binary text".into());
    }
    let digest = hash(&doc, text.as_bytes());
    Ok((doc, text, digest))
}

fn transform(doc: &mut Document, items: &[Patch], reverse: bool) -> Result<String, String> {
    let mut shift = 0i64;
    let mut ops = Vec::new();
    for item in items {
        let (at, old, new) = if reverse {
            ((item.at as i64 + shift) as u64, &item.new, &item.old)
        } else {
            (item.at as u64, &item.old, &item.new)
        };
        if doc.read(at, old.len()).map_err(err)? != old.as_bytes() {
            return Err("edit no longer matches".into());
        }
        ops.push((at, old.len() as u64, new.as_bytes().to_vec()));
        shift += item.new.len() as i64 - item.old.len() as i64;
    }
    doc.replace_many(&ops).map_err(err)?;
    if doc.len() + if doc.encoding_name() == "UTF-8 BOM" { 3 } else { 0 } > MAX_SYMBOL_SOURCE as u64 {
        return Err("result exceeds 4 MiB".into());
    }
    let bytes = doc.read(0, doc.len() as usize).map_err(err)?;
    if bytes.starts_with(b"\xef\xbb\xbf") && doc.encoding_name() == "UTF-8" {
        return Err("edit would change the BOM".into());
    }
    Ok(hash(doc, &bytes))
}

fn plan_file(path: PathBuf, changes: Vec<Edit>) -> Result<Change, String> {
    let (mut doc, text, before) = snapshot(&path)?;
    let mut edits = Vec::new();
    for item in changes {
        if item.blake3.as_ref().is_some_and(|h| h != &before) {
            return Err("source fingerprint changed".into());
        }
        if item.old.is_empty() || item.old == item.new || item.new.contains('\0') {
            return Err("give nonempty old text and a different text replacement".into());
        }
        let range = match item.line {
            None => 0..text.len(),
            Some(n) => {
                let start = match n {
                    0 => return Err("line numbers start at one".into()),
                    1 => 0,
                    _ => memchr::memchr_iter(b'\n', text.as_bytes())
                        .nth(n - 2)
                        .map(|i| i + 1)
                        .ok_or("line outside file")?,
                };
                let length = text[start..]
                    .split_inclusive('\n')
                    .next()
                    .ok_or("line outside file")?
                    .len();
                start..start + length
            }
        };
        let at = range.start + text[range.clone()].find(&item.old).ok_or("old text not found")?;
        let next = at + item.old.chars().next().unwrap().len_utf8();
        if text[next..range.end].contains(&item.old) {
            return Err("ambiguous old text, give a line or more context".into());
        }
        let line = memchr::memchr_iter(b'\n', &text.as_bytes()[..at]).count() + 1;
        edits.push(Patch {
            at,
            line,
            old: item.old,
            new: item.new,
        });
    }
    edits.sort_by_key(|e| e.at);
    let after = transform(&mut doc, &edits, false)?;
    if before == after {
        return Err("edits cancel each other".into());
    }
    Ok(Change {
        path,
        before,
        after,
        edits,
    })
}

fn create(path: &Path, bytes: &[u8]) -> Result<(), String> {
    let mut f = File::create_new(path).map_err(err)?;
    f.write_all(bytes).and_then(|_| f.sync_all()).map_err(err)
}
fn mark(dir: &Path, name: &str) -> Result<(), String> {
    create(&dir.join(name), b"1")
}
fn state(dir: &Path) -> &'static str {
    for name in ["undone", "aborted", "reverting", "applied", "started"] {
        if dir.join(name).exists() {
            return name;
        }
    }
    "preview"
}

fn preview(store: &Path, changes: Vec<Edit>) -> Result<Value, String> {
    if !(1..=256).contains(&changes.len()) {
        return Err("give 1 to 256 changes".into());
    }
    let mut grouped = BTreeMap::new();
    let mut total = 0u64;
    for change in changes {
        let path = checked(&change.path).map_err(|e| format!("{}: {e}", change.path.display()))?;
        if !grouped.contains_key(&path) {
            total += fs::metadata(&path).map_err(err)?.len();
        }
        total += (change.old.len() + change.new.len()) as u64;
        if total > 64 << 20 {
            return Err("edit set exceeds 64 MiB".into());
        }
        grouped.entry(path).or_insert_with(Vec::new).push(change);
    }
    let files: Vec<Change> = each_owned(grouped.into_iter().collect(), |(path, items): (PathBuf, Vec<Edit>)| {
        plan_file(path.clone(), items).map_err(|e| format!("{}: {e}", path.display()))
    })
    .into_iter()
    .collect::<Result<_, _>>()?;
    let nonce = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_err(err)?
        .as_nanos();
    let plan = Plan {
        nonce,
        pid: std::process::id(),
        files,
    };
    let bytes = serde_json::to_vec(&plan).map_err(err)?;
    let id = blake3::hash(&bytes).to_string();
    let dir = store.join(&id);
    fs::create_dir(&dir).map_err(err)?;
    create(&dir.join("plan.json"), &bytes)?;
    let sample = |s: &str| s.chars().take(160).collect::<String>();
    let files: Vec<_> = plan
        .files
        .iter()
        .map(|f| {
            json!({"path":f.path,"before":f.before,"after":f.after,
        "edits":f.edits.iter().map(|e|json!({"line":e.line,"offset":e.at,"old":sample(&e.old),"new":sample(&e.new),
            "excerpt":e.old.chars().nth(160).is_some()||e.new.chars().nth(160).is_some()})).collect::<Vec<_>>()})
        })
        .collect();
    crate::agent::limit(
        json!({"status":"preview","id":id,"file_count":files.len(),"files":files}),
        100_000,
        &["files"],
    )
}

fn stage(f: &Change, reverse: bool) -> Result<Document, String> {
    let (mut doc, _, current) = snapshot(&f.path)?;
    let (expect, target) = if reverse {
        (&f.after, &f.before)
    } else {
        (&f.before, &f.after)
    };
    if &current != expect {
        return Err("content changed since preview or apply".into());
    }
    if &transform(&mut doc, &f.edits, reverse)? != target {
        return Err("result fingerprint mismatch".into());
    }
    Ok(doc)
}

// A save can finish just before process death. Only reverse a file for
// which a write was attempted and whose complete bytes still match.
fn restore(dir: &Path, plan: &Plan) -> Result<(), String> {
    let mut failures = Vec::new();
    for (i, f) in plan.files.iter().enumerate().rev() {
        if !dir.join(format!("saving-{i}")).exists() {
            continue;
        }
        let undo = || -> Result<(), String> {
            let (mut doc, _, current) = snapshot(&f.path)?;
            if current == f.before {
                return Ok(());
            }
            if current != f.after {
                return Err("file changed, left untouched".into());
            }
            if transform(&mut doc, &f.edits, true)? != f.before {
                return Err("restore fingerprint mismatch".into());
            }
            doc.save(&f.path).map_err(err)
        };
        if let Err(e) = undo() {
            failures.push(format!("{}: {e}", f.path.display()));
        }
    }
    if !failures.is_empty() {
        return Err(failures.join(", "));
    }
    mark(
        dir,
        if dir.join("applied").exists() {
            "undone"
        } else {
            "aborted"
        },
    )
}

fn apply(dir: &Path, plan: &Plan) -> Result<(), String> {
    // Every file must be valid before the first save. Keep the open document
    // so that save also checks changes between this preflight and its turn.
    let staged: Vec<Document> = linework_project::change::each(&plan.files, |f| {
        stage(f, false).map_err(|e| format!("{}: {e}", f.path.display()))
    })
    .into_iter()
    .collect::<Result<_, _>>()?;
    mark(dir, "started")?;
    let write = || -> Result<(), String> {
        for (i, (file, mut doc)) in plan.files.iter().zip(staged).enumerate() {
            mark(dir, &format!("saving-{i}"))?;
            doc.save(&file.path)
                .map_err(|e| format!("{}: {e}", file.path.display()))?;
        }
        mark(dir, "applied")
    };
    if let Err(failure) = write() {
        return match restore(dir, plan) {
            Ok(()) => Err(format!("{failure}. Rolled back.")),
            Err(e) => Err(format!("{failure}. Recovery incomplete: {e}")),
        };
    }
    Ok(())
}

fn valid(id: &str) -> bool {
    id.len() == 64 && id.bytes().all(|b| b.is_ascii_hexdigit())
}
pub fn run(input: Input, profile: &Path) -> Result<Value, String> {
    let store = profile.join("transactions");
    fs::create_dir_all(&store).map_err(err)?;
    let actions = [
        input.changes.is_some(),
        input.apply.is_some(),
        input.undo.is_some(),
        input.recover.is_some(),
        input.list == Some(true),
    ];
    if actions.iter().filter(|x| **x).count() != 1 {
        return Err("choose one of changes, apply, undo, recover or list".into());
    }
    if let Some(changes) = input.changes {
        return preview(&store, changes);
    }
    if input.list == Some(true) {
        let mut plans = Vec::new();
        for entry in fs::read_dir(&store).map_err(err)? {
            let entry = entry.map_err(err)?;
            let name = entry.file_name().to_string_lossy().into_owned();
            if valid(&name) && entry.path().join("plan.json").is_file() {
                plans.push(json!({"id":name,"status":state(&entry.path())}));
            }
        }
        return crate::agent::limit(json!({"plans":plans}), 100_000, &["plans"]);
    }
    let (op, id) = match (input.apply, input.undo, input.recover) {
        (Some(i), _, _) => ("apply", i),
        (_, Some(i), _) => ("undo", i),
        (_, _, Some(i)) => ("recover", i),
        _ => unreachable!(),
    };
    if !valid(&id) {
        return Err("invalid plan id".into());
    }
    let lock = OpenOptions::new()
        .read(true)
        .write(true)
        .create(true)
        .truncate(false)
        .open(store.join("writer.lock"))
        .map_err(err)?;
    lock.try_lock().map_err(|e| format!("cannot lock edit journal: {e}"))?;
    let dir = store.join(&id);
    let data = fs::read(dir.join("plan.json")).map_err(err)?;
    if blake3::hash(&data).to_string() != id {
        return Err("plan changed or incomplete".into());
    }
    let plan: Plan = serde_json::from_slice(&data).map_err(err)?;
    match (op, state(&dir)) {
        ("apply", "preview") => apply(&dir, &plan),
        ("undo", "applied") => {
            for file in &plan.files {
                stage(file, true).map_err(|e| format!("{}: {e}", file.path.display()))?;
            }
            mark(&dir, "reverting")?;
            restore(&dir, &plan)
        }
        ("recover", "started" | "reverting") => restore(&dir, &plan),
        (_, s) => Err(format!("cannot {op} plan in state {s}")),
    }
    .map_err(|e| format!("plan {id}: {e}"))?;
    Ok(json!({"status":state(&dir),"id":id,"files":plan.files.len()}))
}
#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn failed_second_journal_step_rolls_back_the_first_save() {
        let root = tempfile::tempdir().unwrap();
        let mut files = Vec::new();
        for name in ["a", "b"] {
            let path = root.path().join(name);
            fs::write(&path, b"original").unwrap();
            let op = Edit {
                path: path.clone(),
                old: "original".into(),
                new: "changed".into(),
                line: None,
                blake3: None,
            };
            files.push(plan_file(checked(&path).unwrap(), vec![op]).unwrap());
        }
        let plan = Plan {
            nonce: 0,
            pid: 0,
            files,
        };
        // A preexisting marker forces the exact create_new call after save 1 to fail.
        mark(root.path(), "saving-1").unwrap();
        let e = apply(root.path(), &plan).unwrap_err();
        assert!(e.contains("Rolled back"), "{e}");
        assert_eq!(state(root.path()), "aborted");
        for f in &plan.files {
            assert_eq!(fs::read(&f.path).unwrap(), b"original");
        }
    }
}
