//! Capture a command once. Keep the combined byte stream even for an unknown failure.
use crate::chunks;
use regex::Regex;
use serde::Deserialize;
use serde_json::{json, Value};
use std::{
    collections::HashSet,
    fs, io,
    path::{Path, PathBuf},
    process::{Command, Stdio},
    sync::LazyLock,
};

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Log {
    pub log: PathBuf,
    pub exit_code: Option<i32>,
    pub budget: Option<usize>,
}

const BLOCK: usize = 1 << 20;
const LINE: usize = 64 << 10;
const LIMIT: usize = 256;
static ANSI: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"\x1b\[[0-9;?]*[ -/]*[@-~]").unwrap());
static ERROR: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(
    r"(?i)(?:^(?:error(?:\[[^]]+\])?[: ]|fatal:|failures?: |failed |panic:|assertion |exception:|traceback \(|E {2,}|left: |right: |-->|caused by:)|panicked at|: (?:fatal )?error\b|\.py:\d+:|: (?:\w*Error|\w*Exception):|\.{3} FAILED$|\btest result: FAILED|^test .+ failed$|^x .+ \[\d+ )"
).unwrap()
});

#[derive(Default)]
struct Findings {
    seen: HashSet<String>,
    rows: Vec<Value>,
    rerun: Vec<String>,
    incomplete: bool,
    root: bool,
}

impl Findings {
    fn add(&mut self, no: u64, msg: &str, details: Value) {
        let text = msg.trim();
        if text.is_empty() {
            return;
        }
        let key = format!("{text}{details}");
        if self.seen.contains(&key) {
            return;
        }
        if self.seen.len() == LIMIT {
            self.incomplete = true;
            return;
        }
        self.seen.insert(key);
        if let Some((_, args)) = text.split_once("to rerun pass ") {
            let target = args.trim().trim_matches('`');
            self.rerun.push(target.to_owned());
        } else if let Some(py) = text.strip_prefix("FAILED ").and_then(|s| s.split(" - ").next()) {
            if py.contains(".py::") {
                self.rerun.push(py.to_owned());
            }
        }
        let mut row = json!({"log_line":no,"message":text});
        if !details.is_null() {
            row["source"] = details;
        }
        self.rows.push(row);
    }
}

// Only use snippets embedded in a log when replaying it. For a run we
// started, also look up locations inside the requested working directory.
static LOCATION: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(
    r"(?i)^(?:.*panicked at |-->\s*)?(.+\.(?:rs|py|cs|fs|vb|cpp|hpp|cc|c|h|ts|js|go|java))[:(](\d+)(?:[:,](\d+))?\)?(?::|$)"
).unwrap()
});

fn location(text: &str) -> Value {
    let Some(m) = LOCATION.captures(text) else {
        return Value::Null;
    };
    let number = |i| m.get(i).and_then(|v| v.as_str().parse::<usize>().ok());
    json!({"path":&m[1],"line":number(2),"column":number(3)})
}

fn snippets(rows: &mut [Value], dir: &Path) {
    let Ok(work) = std::path::absolute(dir) else { return };
    let Ok(root) = fs::canonicalize(&work) else { return };
    let mut grouped = std::collections::BTreeMap::<PathBuf, Vec<(usize, usize)>>::new();
    for (i, row) in rows.iter().enumerate().take(32) {
        let loc = &row["source"];
        if !loc["text"].is_null() {
            continue;
        }
        if let (Some(path), Some(n)) = (loc["path"].as_str(), loc["line"].as_u64()) {
            if n == 0 || path.starts_with("\\\\") || path.starts_with("//") {
                continue;
            }
            let candidate = work.join(path);
            if !candidate.starts_with(&work) || candidate.components().any(|p| p == std::path::Component::ParentDir) {
                continue;
            }
            grouped.entry(candidate).or_default().push((i, n as usize));
        }
    }
    let results = linework_project::change::each_owned(grouped.into_iter().collect(), |(path, lines)| {
        let path = fs::canonicalize(path).ok()?;
        if !path.starts_with(&root) || !path.is_file() {
            return None;
        }
        let source = crate::read::code(path.to_str()?).ok()?;
        let all = source.lines().collect::<Vec<_>>();
        Some(
            lines
                .into_iter()
                .filter_map(|(i, n)| {
                    all.get(n - 1)
                        .map(|s| (i, s.trim().chars().take(300).collect::<String>()))
                })
                .collect::<Vec<_>>(),
        )
    });
    for (i, text) in results.into_iter().flatten().flatten() {
        rows[i]["source"]["text"] = json!(text);
    }
}

fn event(line: &str) -> Option<(String, Value)> {
    if line.starts_with('{') {
        let v: Value = serde_json::from_str(line).ok()?;
        let msg = if v["reason"] == "compiler-message" {
            &v["message"]
        } else {
            &v
        };
        if matches!(msg["level"].as_str(), Some("error" | "failure-note")) {
            let span = msg["spans"]
                .as_array()
                .and_then(|spans| spans.iter().find(|s| s["is_primary"] == true));
            let source = span.map(|s| {
                json!({"path":s["file_name"],"line":s["line_start"],
                "column":s["column_start"],"text":s["text"][0]["text"],"code":msg["code"]["code"]})
            });
            return Some((msg["message"].as_str()?.to_owned(), source.unwrap_or(Value::Null)));
        }
        if v["event"] == "failed" {
            return Some((format!("FAILED {}", v["name"].as_str().unwrap_or("test")), Value::Null));
        }
        return None;
    }
    ERROR.is_match(line).then(|| (line.to_owned(), location(line)))
}

#[derive(Default)]
struct Part {
    lines: u64,
    events: Vec<(u64, String, Value)>,
    incomplete: bool,
    tail: Option<String>,
}

// A worker owns lines starting inside its block. A bounded overlap prevents a
// generated megabyte-long line from forcing a whole-log allocation.
fn part(file: &fs::File, length: u64, index: usize) -> io::Result<Part> {
    let start = index as u64 * BLOCK as u64;
    let at = start.saturating_sub(1);
    let end = (start + BLOCK as u64).min(length);
    let mut b = vec![0; ((end + LINE as u64).min(length) - at) as usize];
    if chunks::read_at(file, at, &mut b)? != b.len() {
        return Err(io::Error::new(
            io::ErrorKind::UnexpectedEof,
            "log changed while reading",
        ));
    }
    let mut from = if start == 0 {
        0
    } else {
        memchr::memchr(b'\n', &b).map_or(b.len(), |i| i + 1)
    };
    let mut p = Part::default();
    let mut context: usize = 0;
    let mut tail = None;
    while from < (end - at) as usize {
        p.lines += 1;
        let limit = b.len().min(from + LINE);
        let next = memchr::memchr(b'\n', &b[from..limit]).map(|n| from + n);
        let stop = next.unwrap_or(limit);
        if next.is_none() && at + (stop as u64) < length {
            p.incomplete = true;
        }
        let line = String::from_utf8_lossy(&b[from..stop]);
        let clean = ANSI.replace_all(&line, "");
        let s = clean.trim();
        if !s.is_empty() {
            if s.starts_with("-->") {
                context = 4;
            }
            let item = event(s).or_else(|| {
                (context > 0 && s.contains('|') && s.starts_with(|c: char| c.is_ascii_digit()))
                    .then(|| (s.to_owned(), Value::Null))
            });
            if let Some((msg, detail)) = item {
                if p.events.len() < LIMIT {
                    p.events.push((p.lines, msg, detail));
                } else {
                    p.incomplete = true;
                }
            }
            context = context.saturating_sub(1);
            tail = Some((from, stop));
        }
        from = if let Some(n) = next {
            n + 1
        } else {
            memchr::memchr(b'\n', &b[stop..]).map_or(b.len(), |i| stop + i + 1)
        };
    }
    p.tail = tail.map(|(a, end)| String::from_utf8_lossy(&b[a..end]).trim().chars().take(400).collect());
    Ok(p)
}

pub fn summarize(input: Log) -> Result<Value, String> {
    analyze(input, None)
}

fn analyze(input: Log, cwd: Option<&Path>) -> Result<Value, String> {
    let path = std::path::absolute(&input.log).map_err(|e| e.to_string())?;
    let file = fs::File::open(&path).map_err(|e| format!("{}: {e}", path.display()))?;
    let length = file.metadata().map_err(|e| e.to_string())?.len();
    let mut found = Findings::default();
    let mut lines = 0;
    let mut last = None;
    let count = length.div_ceil(BLOCK as u64) as usize;
    let absorb = &mut |_: usize, p: Part| -> io::Result<()> {
        for (n, msg, details) in p.events {
            if !msg.starts_with("error: test failed")
                && !msg.starts_with("test result:")
                && !msg.starts_with("error: could not compile")
                && !msg.starts_with("error: build failed")
            {
                found.root = true;
            }
            found.add(lines + n, &msg, details);
        }
        if p.tail.is_some() {
            last = p.tail;
        }
        lines += p.lines;
        found.incomplete |= p.incomplete;
        Ok(())
    };
    if count == 1 {
        part(&file, length, 0).and_then(|p| absorb(0, p))
    } else {
        chunks::tasks(count, 8, &|i| part(&file, length, i), absorb)
    }
    .map_err(|e| e.to_string())?;
    if file.metadata().map_err(|e| e.to_string())?.len() != length {
        found.incomplete = true;
    }
    if let Some(dir) = cwd {
        snippets(&mut found.rows, dir);
    }
    let unknown = input.exit_code != Some(0) && !found.root;
    let mut answer = json!({"log":path,"bytes":length,"lines":lines,"exit_code":input.exit_code,
        "incomplete":found.incomplete || unknown,"rerun_targets":found.rerun,"diagnostics":found.rows});
    if unknown {
        answer["last_line"] = json!(last);
        if answer.to_string().len() + 1 > input.budget.unwrap_or(16_384) {
            answer.as_object_mut().unwrap().remove("last_line");
            answer["truncated"] = json!(true);
        }
    }
    crate::agent::limit(
        answer,
        input.budget.unwrap_or(16_384),
        &["diagnostics", "rerun_targets"],
    )
}

pub fn run(words: &[String]) -> Result<(Value, i32), String> {
    let (opts, command) = words.split_at(words.iter().position(|a| a == "--").unwrap_or(words.len()));
    let mut flags = crate::agent::options(opts, &["--log", "--exit-code", "--cwd", "--budget"])?;
    let budget = flags
        .remove("--budget")
        .map(|s| s.parse::<usize>().map_err(|_| "invalid budget"))
        .transpose()?;
    if let Some(path) = flags.remove("--log") {
        if !command.is_empty() || flags.contains_key("--cwd") {
            return Err("choose --log or -- COMMAND".into());
        }
        let exit_code = flags
            .remove("--exit-code")
            .map(|s| s.parse::<i32>().map_err(|_| "invalid exit code"))
            .transpose()?;
        return Ok((
            summarize(Log {
                log: path.into(),
                exit_code,
                budget,
            })?,
            0,
        ));
    }
    if command.len() < 2 || flags.contains_key("--exit-code") {
        return Err("give -- COMMAND [ARG...] or --log FILE".into());
    }
    if budget.is_some_and(|b| b < 512) {
        return Err("allow at least 512 bytes for the run status and log path".into());
    }
    let cwd = flags.remove("--cwd").unwrap_or_else(|| ".".into());
    let dir = crate::profile().join("diagnostics");
    fs::create_dir_all(&dir).map_err(|e| e.to_string())?;
    let temp = tempfile::Builder::new()
        .prefix("run-")
        .suffix(".log")
        .tempfile_in(dir)
        .map_err(|e| e.to_string())?;
    let log = temp.path().to_owned();
    let output = temp.as_file().try_clone().map_err(|e| e.to_string())?;
    let err = output.try_clone().map_err(|e| e.to_string())?;
    let status = Command::new(&command[1])
        .args(&command[2..])
        .current_dir(Path::new(&cwd))
        .stdin(Stdio::null())
        .stdout(output)
        .stderr(err)
        .status()
        .map_err(|e| format!("could not launch {}: {e}", command[1]))?;
    let code = status.code().unwrap_or(1);
    temp.keep().map_err(|e| e.to_string())?;
    let report = analyze(
        Log {
            log: log.clone(),
            exit_code: Some(code),
            budget,
        },
        Some(Path::new(&cwd)),
    )
    .unwrap_or_else(|e| json!({"exit_code":code,"log":log,"incomplete":true,"report_error":e}));
    Ok((report, code))
}
