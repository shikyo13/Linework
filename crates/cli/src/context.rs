//! A bounded, read-only view of a worktree change and references to its symbols.
use linework_project::{index_file, outline, Scope, MAX_SYMBOL_SOURCE};
use linework_search::{sweep, walk};
use serde::Deserialize;
use serde_json::{json, Value};
use std::{
    collections::{BTreeMap, BTreeSet},
    io::Read,
    path::{Path, PathBuf},
    process::{Command, Stdio},
    sync::Mutex,
};

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Context {
    pub root: Option<PathBuf>,
    pub at: Option<String>,
    pub base: Option<String>,
    pub budget: Option<usize>,
}
pub fn cli(args: &[String]) -> Result<Value, String> {
    let mut opts = crate::agent::options(args, &["--root", "--at", "--base", "--budget"])?;
    run(Context {
        root: opts.remove("--root").map(Into::into),
        at: opts.remove("--at"),
        base: opts.remove("--base"),
        budget: opts
            .remove("--budget")
            .map(|s| s.parse().map_err(|_| "invalid budget"))
            .transpose()?,
    })
}

// No shell, diff drivers, text conversions, or recursive submodule commands.
// Stop before attempting to retain an unbounded diff in memory.
fn git(root: &Path, args: &[&str]) -> Result<String, String> {
    let mut child = Command::new("git")
        .current_dir(root)
        .args(["--no-pager", "-c", "core.quotePath=false"])
        .args(args)
        .stdin(Stdio::null())
        .stderr(Stdio::null())
        .stdout(Stdio::piped())
        .spawn()
        .map_err(|e| e.to_string())?;
    let mut bytes = Vec::new();
    const MAX: usize = 8 << 20;
    let read = child
        .stdout
        .take()
        .unwrap()
        .take(MAX as u64 + 1)
        .read_to_end(&mut bytes);
    if read.is_err() || bytes.len() > MAX {
        let _ = child.kill();
    }
    let status = child.wait().map_err(|e| e.to_string())?;
    read.map_err(|e| e.to_string())?;
    if bytes.len() > MAX {
        return Err("diff exceeds 8 MiB, focus on one FILE:LINE with --at".into());
    }
    if !status.success() {
        return Err(format!(
            "git {} failed in {}. Check the repository and base revision.",
            args[0],
            root.display()
        ));
    }
    String::from_utf8(bytes).map_err(|_| "diff contains non-UTF-8 text, use --at FILE:LINE".into())
}

#[derive(Default)]
struct Hunk {
    path: String,
    start: u64,
    count: u64,
    patch: Vec<String>,
}

fn hunks(diff: &str) -> (Vec<Hunk>, Vec<String>) {
    let mut path = None;
    let mut previous = None;
    let mut inside = false;
    let mut out = Vec::<Hunk>::new();
    let mut skipped = Vec::new();
    for line in diff.lines() {
        if line.starts_with("diff --git ") {
            path = None;
            previous = None;
            inside = false;
        } else if !inside && line.starts_with("--- a/") {
            previous = Some(line[6..].trim_end_matches('\t'));
        } else if !inside && line.starts_with("+++ b/") {
            path = Some(line[6..].trim_end_matches('\t'));
        } else if !inside && line.starts_with("+++ ") {
            skipped.push(format!("deleted or unsupported path: {}", previous.unwrap_or(line)));
        } else if !inside && line.starts_with("Binary files ") {
            skipped.push(line.chars().take(240).collect());
        } else if let Some(h) = line.strip_prefix("@@ ") {
            let Some(file) = path else {
                continue;
            };
            let Some(range) = h.split_whitespace().nth(1).and_then(|s| s.strip_prefix('+')) else {
                continue;
            };
            let (start, count) = range.split_once(',').unwrap_or((range, "1"));
            let (Ok(start), Ok(count)) = (start.parse(), count.parse()) else {
                continue;
            };
            inside = true;
            out.push(Hunk {
                path: file.into(),
                start,
                count,
                patch: Vec::new(),
            });
        } else if inside && line.starts_with(['-', '+']) {
            let h = out.last_mut().unwrap();
            let clipped = h.patch.len() >= 8 || line.chars().nth(300).is_some();
            if h.patch.len() < 8 {
                h.patch.push(line.chars().take(300).collect());
            }
            if clipped {
                if skipped.last().is_none_or(|s| !s.ends_with(&h.path)) {
                    skipped.push(format!("patch excerpt: {}", h.path));
                }
            }
        }
    }
    (out, skipped)
}

fn focus(root: &Path, at: &str) -> Result<Hunk, String> {
    let (p, n) = at.rsplit_once(':').ok_or("expected FILE:LINE")?;
    let start = n
        .parse::<u64>()
        .ok()
        .filter(|n| *n > 0)
        .ok_or("expected a positive line number")?;
    let path = std::fs::canonicalize(root.join(p)).map_err(|e| format!("{p}: {e}"))?;
    let path = path
        .strip_prefix(root)
        .map_err(|_| "file is outside the root")?
        .to_string_lossy()
        .replace('\\', "/");
    Ok(Hunk {
        path,
        start,
        count: 1,
        patch: Vec::new(),
    })
}

fn near(scope: &Scope, start: u64, end: u64) -> bool {
    scope.line <= end && scope.end_line >= start
}
fn test_file(path: &str, name: &str, body: &[&str], line: usize) -> bool {
    let file = path.to_ascii_lowercase();
    file.split('/').any(|s| {
        matches!(s, "tests" | "test" | "__tests__")
            || s.starts_with("test_")
            || s.contains(".test.")
            || s.contains(".spec.")
            || s.ends_with("_test.go")
            || s.ends_with("_test.py")
            || s.ends_with("tests.cs")
    }) || name.starts_with("test_")
        || name.starts_with("Test")
        || body
            .get(line.saturating_sub(4)..line.saturating_sub(1))
            .is_some_and(|rows| {
                rows.iter()
                    .any(|s| matches!(s.trim(), "#[test]" | "#[tokio::test]" | "[Fact]" | "[Test]" | "@Test"))
            })
}

#[derive(Default)]
struct Uses {
    callers: Vec<Value>,
    tests: Vec<Value>,
    other: Vec<Value>,
    incomplete: bool,
}
impl Uses {
    fn push(&mut self, kind: usize, v: Value) {
        let rows = match kind {
            0 => &mut self.tests,
            1 => &mut self.callers,
            _ => &mut self.other,
        };
        if rows.len() < 256 {
            rows.push(v);
        } else {
            self.incomplete = true;
        }
    }
    fn sort(&mut self) {
        for rows in [&mut self.callers, &mut self.tests, &mut self.other] {
            rows.sort_by(|a, b| {
                a["path"]
                    .as_str()
                    .cmp(&b["path"].as_str())
                    .then(a["line"].as_u64().cmp(&b["line"].as_u64()))
            });
        }
    }
}

fn references(root: &Path, names: &BTreeSet<String>) -> Result<Uses, String> {
    if names.is_empty() {
        return Ok(Uses::default());
    }
    let result = Mutex::new(Uses::default());
    let failed = |_: &str, _: &str| result.lock().unwrap().incomplete = true;
    let options = walk::Options {
        batch: 4,
        max_filesize: Some(MAX_SYMBOL_SOURCE as u64),
        base: Some(root),
        skip_folders: &["target", "node_modules", "__pycache__", "bin", "obj"],
        failure: Some(&failed),
        ..Default::default()
    };
    let scan = |file: &sweep::FileRead, _: &mut Vec<u8>| {
        let no = sweep::Outcome::default();
        if !file.complete || file.bytes.contains(&0) {
            return no;
        }
        let Ok(text) = std::str::from_utf8(file.bytes) else {
            return no;
        };
        let wanted: Vec<_> = names.iter().filter(|n| text.contains(n.as_str())).collect();
        if wanted.is_empty() {
            return no;
        }
        let path = file.found.path;
        let index = index_file(Path::new(path), text);
        let mut hits = Vec::new();
        for name in wanted {
            for hit in index.references(name) {
                hits.push(hit);
                if hits.len() == 256 {
                    break;
                }
            }
            if hits.len() == 256 {
                break;
            }
        }
        if hits.is_empty() {
            return no;
        }
        let scopes = outline(Path::new(path), text);
        let lines = text.lines().collect::<Vec<_>>();
        let hash = blake3::hash(file.bytes).to_hex().to_string();
        let mut rows = Vec::new();
        for hit in &hits {
            let owner = scopes
                .iter()
                .rev()
                .find(|(_, s)| near(s, hit.line, hit.line))
                .map(|(_, s)| s);
            let name = owner.map(|o| o.name.as_str()).unwrap_or("");
            let test = test_file(path, name, &lines, owner.map_or(hit.line, |s| s.line) as usize);
            let call = text
                .get(hit.offset as usize + hit.name.len()..)
                .is_some_and(|s| s.trim_start().starts_with('('));
            let snippet = lines
                .get((hit.line as usize).saturating_sub(1))
                .unwrap_or(&"")
                .trim()
                .chars()
                .take(240)
                .collect::<String>();
            rows.push((
                if test {
                    0
                } else if call {
                    1
                } else {
                    2
                },
                json!({
                    "path":path,"line":hit.line,"column":hit.column,"name":hit.name,
                    "enclosing":name,"text":snippet,"blake3":hash
                }),
            ));
        }
        let mut all = result.lock().unwrap();
        all.incomplete |= hits.len() == 256 || index.limited;
        for (kind, row) in rows {
            all.push(kind, row);
        }
        no
    };
    sweep::files(root, options, false, &scan).map_err(|e| e.to_string())?;
    let mut uses = result.into_inner().unwrap();
    uses.sort();
    Ok(uses)
}

pub fn run(input: Context) -> Result<Value, String> {
    let dir = input.root.as_deref().unwrap_or(Path::new("."));
    let mut root = std::fs::canonicalize(dir).map_err(|e| e.to_string())?;
    let (base, work, mut notes) = if let Some(at) = input.at.as_deref() {
        if input.base.is_some() {
            return Err("choose either at or base".into());
        }
        (None, vec![focus(&root, at)?], Vec::new())
    } else {
        let path = git(dir, &["rev-parse", "--show-toplevel"])?;
        root = std::fs::canonicalize(path.trim_end()).map_err(|e| e.to_string())?;
        let rev = format!("{}^{{commit}}", input.base.as_deref().unwrap_or("HEAD"));
        let id = git(&root, &["rev-parse", "--verify", "--end-of-options", &rev])?
            .trim()
            .to_owned();
        let diff = git(
            &root,
            &[
                "diff",
                "--no-color",
                "--no-ext-diff",
                "--no-textconv",
                "--no-renames",
                "--ignore-submodules=all",
                "--src-prefix=a/",
                "--dst-prefix=b/",
                "-U0",
                &id,
                "--",
            ],
        )?;
        let (h, notes) = hunks(&diff);
        (Some(id), h, notes)
    };
    let mut paths = BTreeMap::new();
    for h in work {
        paths.entry(h.path.clone()).or_insert_with(Vec::new).push(h);
    }
    let mut changed = Vec::new();
    let mut names = BTreeSet::new();
    let mut defs = Vec::new();
    let mut seen = BTreeSet::new();
    let mut paths = paths.into_iter();
    loop {
        let batch: Vec<_> = paths.by_ref().take(8).collect();
        if batch.is_empty() {
            break;
        }
        let loaded = linework_project::change::each_owned(batch, |(path, hunks): (String, Vec<Hunk>)| {
            let src = std::fs::canonicalize(root.join(&path))
                .ok()
                .filter(|p| p.starts_with(&root) && p.is_file())
                .and_then(|p| crate::read::code(p.to_str()?).ok());
            let data = src.map(|text| {
                let scopes = outline(Path::new(&path), &text);
                (text, scopes)
            });
            (path, hunks, data)
        });
        for (path, hunks, data) in loaded {
            let Some((text, scopes)) = data else {
                notes.push(format!("unreadable or over 4 MiB: {path}"));
                continue;
            };
            let hash = blake3::hash(text.as_bytes()).to_hex().to_string();
            let lines: Vec<_> = text.lines().collect();
            for h in hunks {
                if changed.len() >= 1024 || defs.len() >= 1024 {
                    notes.push("change list limited to 1024 entries".into());
                    break;
                }
                let start = h.start.max(1);
                if input.at.is_some() && start > lines.len() as u64 {
                    return Err(format!("line {start} is past the end of {path}"));
                }
                let end = start.saturating_add(h.count.saturating_sub(1));
                let snippet = lines
                    .get(start as usize - 1)
                    .unwrap_or(&"")
                    .chars()
                    .take(300)
                    .collect::<String>();
                changed.push(
                    json!({"path":path,"line":start,"count":h.count,"patch":h.patch,"text":snippet,"blake3":hash}),
                );
                for (_, scope) in scopes.iter().rev().filter(|(_, s)| near(s, start, end)) {
                    if defs.len() >= 1024 {
                        notes.push("definition list limited to 1024 entries".into());
                        break;
                    }
                    if !seen.insert((path.clone(), scope.line, scope.end_line, scope.name.clone())) {
                        continue;
                    }
                    let declaration = lines
                        .get(scope.line as usize - 1)
                        .unwrap_or(&"")
                        .trim()
                        .chars()
                        .take(300)
                        .collect::<String>();
                    defs.push(json!({"name":scope.name,"kind":scope.kind,"path":path,"line":scope.line,"end_line":scope.end_line,"declaration":declaration}));
                    if scope.name.len() <= 128
                        && matches!(
                            scope.kind.as_str(),
                            "method" | "function" | "class" | "interface" | "definition" | "type"
                        )
                    {
                        names.insert(scope.name.clone());
                    }
                }
            }
        }
    }
    if names.len() > 32 {
        notes.push("references limited to 32 names".to_string());
        names = names.into_iter().take(32).collect();
    }
    let uses = references(&root, &names)?;
    let value = json!({"root":root,"base":base,"changes":changed,"definitions":defs,
        "callers":uses.callers,"tests":uses.tests,"references":uses.other,"notes":notes,
        "coverage":"Static spelling matches in supported source files up to 4 MiB. Callers and tests are candidates. Dynamic calls, ignored paths and generated files may be absent.",
        "incomplete":uses.incomplete || !notes.is_empty()});
    crate::agent::limit(
        value,
        input.budget.unwrap_or(32_768),
        &["references", "callers", "tests", "definitions", "changes", "notes"],
    )
}
