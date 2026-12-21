//! Local tool activity, shared by the independently built Runway, Layers and lw CLIs.
//! Only fixed labels, durations and validated Runway receipt IDs cross this boundary.
use serde_json::{json, Value};
use std::{
    env,
    fs::{self, File, OpenOptions},
    io::{self, Write},
    path::Path,
    sync::Mutex,
    time::{Instant, SystemTime, UNIX_EPOCH},
};

const TOOL: &str = env!("CARGO_BIN_NAME");
const LIMIT: u64 = 16 << 20;
const DAYS: u64 = 7;
static LOG: Mutex<Option<(u64, File)>> = Mutex::new(None);

pub fn client() -> &'static str {
    let present = |key| env::var_os(key).is_some_and(|s| !s.is_empty());
    match (
        present("CODEX_THREAD_ID"),
        present("CLAUDE_CODE_SESSION_ID") || present("CLAUDECODE"),
        present("ANTIGRAVITY_CONVERSATION_ID")
            || present("ANTIGRAVITY_SESSION_ID")
            || present("ANTIGRAVITY_AGENT")
            || present("GEMINI_CLI"),
    ) {
        (true, false, false) => "codex",
        (false, true, false) => "claude",
        (false, false, true) => "antigravity",
        (false, false, false) => "cli",
        _ => "mixed",
    }
}

fn label<'a>(name: &str, choices: &'a str, fallback: &'a str) -> &'a str {
    choices
        .split_ascii_whitespace()
        .find(|&s| s == name)
        .unwrap_or(fallback)
}
fn category(s: &str) -> &'static str {
    if s.contains("no Layers repository") {
        "no_repo"
    } else if s.contains("no project here") {
        "no_project"
    } else if s.contains("unregistered") || s.contains("not approved") {
        "unapproved"
    } else if s.contains("stale") || s.contains("changed since") {
        "stale"
    } else if s.contains("conflict") || s.contains("overlap") {
        "conflict"
    } else if s.contains("timed out") || s.contains("timeout") {
        "timeout"
    } else if s.contains("cancel") {
        "cancelled"
    } else if s.contains("cannot find") || s.contains("No such file") || s.contains("not found") {
        "missing"
    } else if s.contains("denied") || s.contains("permission") {
        "permission"
    } else if s.contains("lock") {
        "locked"
    } else if s.contains("no tool ") || s.contains("unsupported session operation") {
        "unsupported"
    } else if s.contains("invalid")
        || s.contains(" needs ")
        || s.contains("expected")
        || s.contains("unknown")
        || s.contains("usage:")
        || s.contains("missing field")
    {
        "input"
    } else {
        "error"
    }
}

#[derive(Clone, Copy)]
pub struct Call {
    start: Instant,
    op: &'static str,
    via: &'static str,
    agent: &'static str,
}
impl Call {
    pub fn new(op: &str, via: &'static str, agent: &str) -> Self {
        let start = Instant::now();
        let ops = match TOOL {
            "runway" => "run check auto isolate cache usage observe discover setup doctor test verify build lint affected project resources start status cancel help",
            "lw" | "lw-workspace" => "investigate query compare edit context batch diagnose find search search_count count lines info replace undo changes files defs uses outline show wait open help split cut sort look kept",
            _ => "init status add unstage commit branch switch checkout restore reflog verify recover diff merge resolve revert undo-actor clone push fetch pull bundle receive git review trial session lw checkpoint timeline restore-point check green symbols experiment dependencies undo-work log ls tag show history capture edit undo",
        };
        let op = label(
            op,
            ops,
            if TOOL == "lw" && via == "cli" {
                "find"
            } else {
                "unknown"
            },
        );
        let agent = match label(
            agent,
            "codex claude antigravity mixed cli direct-codex direct-claude direct-antigravity",
            "mcp",
        ) {
            "mcp" if via.starts_with("mcp") => {
                let name = agent.to_ascii_lowercase();
                if name.contains("codex") {
                    "codex"
                } else if name.contains("claude") {
                    "claude"
                } else if name.contains("antigravity") || name.contains("gemini") || name == "agy" {
                    "antigravity"
                } else {
                    "mcp"
                }
            }
            known => known,
        };
        Self {
            start,
            op,
            via,
            agent,
        }
    }

    pub fn finish(self, code: i32, error: &str, value: &Value) {
        let us = self.start.elapsed().as_micros();
        if env::var_os("ZERO_TOOL_LOG").is_some_and(|v| v == "0") {
            return;
        }
        let Ok(now) = SystemTime::now().duration_since(UNIX_EPOCH) else {
            return;
        };
        let steps = value["steps"]
            .as_array()
            .map(Vec::as_slice)
            .unwrap_or_default();
        let count = |s: &str| steps.iter().filter(|v| v["state"] == s).count();
        let state = label(
            value["regression"]["state"].as_str().unwrap_or(""),
            "passing candidate confirmed inconclusive unavailable recovered unstable reused no_baseline same_inputs_failed",
            "none",
        );
        let status = if count("timeout") > 0 {
            "timeout"
        } else if code == 0 && (state == "unstable" || value["layers"]["proof"]["stable"] == false) {
            "unstable"
        } else if code == 0 {
            "ok"
        } else if matches!(TOOL, "lw" | "lw-workspace")
            && self.op == "outline" && code == 1 && error.is_empty() && self.via == "cli"
        {
            "no_outline"
        } else if self.op == "outline" && code == 2 && error.contains("MiB that code is parsed for") {
            "size_limit"
        } else if self.op == "outline" && code == 2 && (error.ends_with("not UTF-8 text") || error.ends_with("not valid UTF-16 text")) {
            "encoding"
        } else if self.op == "outline" && code == 2 && error.contains("Broken pipe") {
            "closed_pipe"
        } else if TOOL == "lw"
            && self.via == "cli"
            && code == 1
            && matches!(self.op, "find" | "search" | "count" | "look")
        {
            "no_match"
        } else if !steps.is_empty() || (self.op == "diagnose" && error.is_empty()) {
            "check_failed"
        } else {
            category(error)
        };
        let run = value["run"].as_str().filter(|id| {
            id.len() <= 48
                && id.split_once('-').is_some_and(|(a, b)| {
                    [a, b]
                        .iter()
                        .all(|s| !s.is_empty() && s.bytes().all(|b| b.is_ascii_digit()))
                })
        });
        let build = option_env!("ZERO_TOOL_BUILD")
            .filter(|s| s.len() <= 32 && s.bytes().all(|b| b.is_ascii_hexdigit() || b == b'.'))
            .unwrap_or(env!("CARGO_PKG_VERSION"));
        let row = json!({"v":1,"ts_ms":now.as_millis(),"tool":TOOL,"build":build,"client":self.agent,
            "via":self.via,"op":self.op,"elapsed_us":us,"code":code,"status":status,"run":run,
            "queue_ms":value["queued_ms"].as_u64().unwrap_or(0),"regression":state,
            "cached":count("cached"),"restored":count("restored"),"steps":steps.len()});
        // Logging must never alter the command's output, exit status or repository.
        let day = now.as_secs() / 86400;
        if cfg!(windows) && self.via == "cli" {
            // A one-shot Windows process pays for a still-open writer at exit.
            // Drop it here, including on errors. MCP reuses the daily handle.
            let _ = append(day, &row, &mut None);
        } else if let Ok(mut log) = LOG.lock() {
            let _ = append(day, &row, &mut log);
        }
    }
}

#[cfg(test)]
#[test]
fn mcp_search_count_has_its_own_activity_label() {
    for client in ["codex", "claude", "antigravity"] {
        let call = Call::new("search_count", "mcp", client);
        assert_eq!(call.op, "search_count");
        assert_eq!(call.agent, client);
    }
    assert_eq!(Call::new("search_count_extra", "mcp", "codex").op, "unknown");
}

fn open(dir: &Path, day: u64) -> io::Result<File> {
    let path = dir.join(format!("{TOOL}-{day}.jsonl"));
    let mut opts = OpenOptions::new();
    opts.append(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        opts.mode(0o600);
    }
    match opts.open(&path) {
        Ok(f) => return Ok(f),
        Err(e) if e.kind() != io::ErrorKind::NotFound => return Err(e),
        _ => {}
    }
    fs::create_dir_all(dir)?;
    let file = match opts.create_new(true).open(&path) {
        Ok(f) => f,
        Err(e) if e.kind() == io::ErrorKind::AlreadyExists => {
            return opts.create_new(false).open(&path)
        }
        Err(e) => return Err(e),
    };
    // Only the creator scans, once per UTC day. Never touch unrelated entries.
    let prefix = format!("{TOOL}-");
    if let Ok(entries) = fs::read_dir(dir) {
        for file in entries.flatten() {
            let name = file.file_name();
            let Some(n) = name
                .to_str()
                .and_then(|s| s.strip_prefix(&prefix))
                .and_then(|s| s.strip_suffix(".jsonl"))
                .and_then(|s| s.parse::<u64>().ok())
            else {
                continue;
            };
            if day.saturating_sub(n) >= DAYS && file.file_type().is_ok_and(|t| t.is_file()) {
                let _ = fs::remove_file(file.path());
            }
        }
    }
    Ok(file)
}

fn append(day: u64, row: &Value, log: &mut Option<(u64, File)>) -> io::Result<()> {
    if log.as_ref().map(|v| v.0) != Some(day) {
        let base = env::var_os("RUNWAY_HOME")
            .map(std::path::PathBuf::from)
            .or_else(|| {
                env::var_os("LOCALAPPDATA")
                    .or_else(|| env::var_os("HOME"))
                    .map(|p| Path::new(&p).join(".runway"))
            })
            .filter(|p| p.is_absolute())
            .ok_or_else(|| io::Error::other("missing log home"))?;
        *log = Some((day, open(&base.join("activity-v1"), day)?));
    }
    if let Some((_, f)) = log.as_mut() {
        let mut buf = serde_json::to_vec(row)?;
        buf.push(b'\n');
        if f.metadata()?.len().saturating_add(buf.len() as u64) <= LIMIT {
            f.write_all(&buf)?;
        }
    }
    Ok(())
}
