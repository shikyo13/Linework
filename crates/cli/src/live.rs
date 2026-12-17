//! Hot handoff for a running lw serve connection. The installed image owns
//! the client pipe. Only a replacement needs a worker and reply thread.
use serde_json::{Value, json};
use std::{
    collections::BTreeMap,
    env, fs,
    io::{self, BufRead, BufReader, Write},
    path::{Path, PathBuf},
    process::{Child, ChildStdin, Command, Stdio},
    sync::{Arc, Mutex, mpsc},
    thread,
    time::Duration,
};

#[path = "events.rs"]
mod events;
type Identity = (u64, u64);
fn identity(path: &Path) -> Option<Identity> {
    let m = fs::symlink_metadata(path).ok()?;
    if !m.is_file() {
        return None;
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        Some((m.dev(), m.ino()))
    }
    #[cfg(windows)]
    {
        use std::os::windows::{fs::MetadataExt, io::AsRawHandle};
        use windows_sys::Win32::Storage::FileSystem::{
            BY_HANDLE_FILE_INFORMATION, GetFileInformationByHandle,
        };
        if m.file_attributes() & 0x400 != 0 {
            return None;
        }
        // Skip images still open for writing, including a direct copy in progress.
        use std::os::windows::fs::OpenOptionsExt;
        let file = fs::File::options().read(true).share_mode(5).open(path).ok()?;
        let mut info = std::mem::MaybeUninit::<BY_HANDLE_FILE_INFORMATION>::uninit();
        // SAFETY: file owns this handle throughout the call. The output
        // points to one writable structure and is used only on success.
        if unsafe { GetFileInformationByHandle(file.as_raw_handle(), info.as_mut_ptr()) } == 0 {
            return None;
        }
        // SAFETY: a successful GetFileInformationByHandle filled the structure.
        let info = unsafe { info.assume_init() };
        Some((
            u64::from(info.dwVolumeSerialNumber),
            u64::from(info.nFileIndexHigh) << 32 | u64::from(info.nFileIndexLow),
        ))
    }
}

#[derive(Default)]
struct Pending {
    // Request IDs are local to this connection. Only wait can run concurrently.
    calls: BTreeMap<String, (Value, bool)>,
    closed: bool,
    wake: Option<mpsc::SyncSender<bool>>,
}
impl Pending {
    fn complete(&mut self, id: &str) -> Option<(Value, bool)> {
        let old = self.calls.remove(id);
        if self.calls.is_empty() {
            if let Some(tx) = self.wake.take() {
                let _ = tx.try_send(true);
            }
        }
        old
    }
}

struct Worker {
    process: Child,
    input: Option<ChildStdin>,
    replies: Option<thread::JoinHandle<()>>,
    pending: Arc<Mutex<Pending>>,
}

impl Drop for Worker {
    fn drop(&mut self) {
        // On client EOF the worker still consumes all already accepted lines.
        self.input.take();
        let _ = self.process.wait();
        if let Some(reader) = self.replies.take() {
            let _ = reader.join();
        }
    }
}

fn send(line: &str) -> io::Result<()> {
    let mut out = io::stdout().lock();
    writeln!(out, "{line}")?;
    out.flush()
}

fn compatible(reply: &Value) -> bool {
    let Some(new) = reply["result"]["tools"].as_array() else {
        return false;
    };
    let catalog = super::catalog();
    catalog["tools"].as_array().is_some_and(|old| {
        old.iter().all(|tool| {
            new.iter()
                .any(|t| t["name"] == tool["name"] && t["inputSchema"] == tool["inputSchema"])
        })
    })
}

#[derive(serde::Deserialize)]
struct Reply {
    id: Value,
}

impl Worker {
    fn open(path: &Path, client: &str, version: &str) -> io::Result<Self> {
        let mut process = Command::new(path)
            .args(["serve", "--worker-v1"])
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .spawn()?;
        let pending = Arc::new(Mutex::new(Pending::default()));
        let input = process.stdin.take();
        let mut lines = BufReader::new(process.stdout.take().expect("piped stdout")).lines();
        let mut worker = Self {
            process,
            input,
            pending: pending.clone(),
            replies: None,
        };
        let (tx, rx) = mpsc::channel();
        let requested = version.to_owned();
        worker.replies = Some(thread::Builder::new().name("lw-replies".into()).spawn(
            move || {
                let mut next = || {
                    lines
                        .next()?
                        .ok()
                        .and_then(|s| serde_json::from_str::<Value>(&s).ok())
                };
                let Some(hello) = next() else { return };
                if hello["id"] != 1
                    || hello["result"]["serverInfo"]["name"] != "linework"
                    || hello["result"]["protocolVersion"] != requested
                {
                    return;
                }
                let Some(tools) = next() else { return };
                if tools["id"] != 2 || !compatible(&tools) || tx.send(()).is_err() {
                    return;
                }
                for line in lines.map_while(Result::ok) {
                    let Ok(reply) = serde_json::from_str::<Reply>(&line) else {
                        break;
                    };
                    let waiting = pending.lock().unwrap().complete(&reply.id.to_string());
                    if waiting.is_some() && send(&line).is_err() {
                        break;
                    }
                }
                let mut state = pending.lock().unwrap();
                state.closed = true;
                if let Some(tx) = state.wake.take() {
                    let _ = tx.try_send(true);
                }
                for (_, (id, _)) in std::mem::take(&mut state.calls) {
                    // Retrying an edit could apply it twice.
                    let _ = send(
                        &json!({"id":id,"jsonrpc":"2.0","error":{"code":-32603,
                    "message":"Linework worker disconnected. Check the outcome before retrying."}})
                        .to_string(),
                    );
                }
            },
        )?);
        let setup = [
            json!({"jsonrpc":"2.0","id":1,"method":"initialize","params":{"clientInfo":{"name":client},"protocolVersion":version}}),
            json!({"jsonrpc":"2.0","method":"notifications/initialized"}),
            json!({"jsonrpc":"2.0","id":2,"method":"tools/list"}),
        ];
        if setup
            .iter()
            .any(|msg| worker.write(&msg.to_string()).is_err())
            || rx.recv_timeout(Duration::from_secs(3)).is_err()
        {
            let _ = worker.process.kill();
            return Err(io::Error::other(
                "replacement did not accept the active tool contract",
            ));
        }
        Ok(worker)
    }

    fn write(&mut self, line: &str) -> io::Result<()> {
        let pipe = self
            .input
            .as_mut()
            .ok_or_else(|| io::Error::other("worker disconnected"))?;
        writeln!(pipe, "{}", line.trim_end())
    }

    fn submit(&mut self, line: &str, id: &Value, wait: bool) -> io::Result<()> {
        {
            let mut pending = self.pending.lock().unwrap();
            if pending.closed {
                return send(
                    &super::answer(id, Err((-32603, "worker exited before request".into())))
                        .to_string(),
                );
            }
            pending.calls.insert(id.to_string(), (id.clone(), wait));
        }
        if self.write(line).is_err() {
            // The reader reports outstanding IDs exactly once on disconnect.
            self.input.take();
        }
        Ok(())
    }

    fn cancel(&mut self, line: &str, key: &str) -> bool {
        let mut state = self.pending.lock().unwrap();
        if !matches!(state.calls.get(key), Some((_, true))) {
            return false;
        }
        state.complete(key);
        drop(state);
        let _ = self.write(line);
        true
    }
}

// The reader still owns the buffered input, including queued show batches.
// Keep a guard through each synchronous dispatch. A refresh can never cut
// across a native edit. Forwarded requests stay pinned in Worker::pending.
pub(super) struct Connection {
    inner: Arc<Mutex<Live>>,
    shutdown: Option<mpsc::SyncSender<bool>>,
    watcher: Option<thread::JoinHandle<()>>,
}

impl Connection {
    pub(super) fn enter(&mut self, message: &Value) -> std::sync::MutexGuard<'_, Live> {
        let mut live = self.inner.lock().unwrap();
        if self.shutdown.is_none() && message["method"] == "initialize" {
            let client = message["params"]["clientInfo"]["name"]
                .as_str().unwrap_or("mcp").to_owned();
            let shared = self.inner.clone();
            let (tx, rx) = mpsc::sync_channel(1);
            let change = tx.clone();
            let images = events::Watch::new(&live.path, move || {
                // Another queued notification covers the same pinned image.
                let _ = change.try_send(true);
            });
            live.signal = Some(tx.clone());
            let label = client.to_ascii_lowercase();
            let name = ["codex", "claude", "antigravity", "gemini", "agy"]
                .into_iter().find(|name| label.contains(name)).unwrap_or("mcp");
            let task = thread::Builder::new().name("lw-idle".into()).spawn(move || {
                while let Ok(true) = images.recv(&rx, true) {
                    let mut state = shared.lock().unwrap();
                    state.draining.retain(|w| !w.pending.lock().unwrap().calls.is_empty());
                    if let Some(worker) = &state.worker {
                        let mut pending = worker.pending.lock().unwrap();
                        if !pending.calls.is_empty() {
                            pending.wake = state.signal.clone();
                            continue;
                        }
                    }
                    if state.failed.is_some_and(|(id, at)| at.elapsed() < Duration::from_secs(30)
                        && identity(&state.path) == Some(id))
                    {
                        continue;
                    }
                    state.refresh(&client);
                }
            });
            if let Ok(task) = task {
                self.watcher = Some(task);
                self.shutdown = Some(tx);
                live.client = name;
                live.report("ready");
            }
        }
        live
    }
}

impl Drop for Connection {
    fn drop(&mut self) {
        if let Some(tx) = self.shutdown.take() {
            let _ = tx.send(false);
        }
        if let Some(task) = self.watcher.take() {
            let _ = task.join();
        }
    }
}

impl Drop for Live {
    fn drop(&mut self) {
        if self.last.is_some() {
            if let Some(path) = &self.receipt {
                let _ = fs::remove_file(path);
            }
        }
    }
}

fn session_path() -> Option<PathBuf> {
    let home = env::var_os("RUNWAY_HOME").map(PathBuf::from).or_else(|| {
        let base = env::var_os("LOCALAPPDATA").or_else(|| env::var_os("HOME"))?;
        Some(PathBuf::from(base).join(".runway"))
    })?;
    home.is_absolute().then(|| home.join("sessions").join(format!("{}.json", std::process::id())))
}

pub(super) struct Live {
    path: PathBuf,
    original: Identity,
    active: Identity,
    worker: Option<Worker>,
    // An older generation can still own a wait, never new commands.
    draining: Vec<Worker>,
    version: String,
    client: &'static str,
    signal: Option<mpsc::SyncSender<bool>>,
    receipt: Option<PathBuf>,
    last: Option<(Option<u32>, &'static str)>,
    failed: Option<(Identity, std::time::Instant)>,
}

impl Live {
    pub(super) fn installed() -> Option<Connection> {
        if env::args_os().nth(2).as_deref() == Some(std::ffi::OsStr::new("--worker-v1")) {
            return None;
        }
        // Pin the resolved executable selected at launch. Never consult the
        // project, PATH, a request argument, or a replacement symlink.
        let path = env::current_exe().ok()?.canonicalize().ok()?;
        let original = identity(&path)?;
        let live = Self {
            path,
            original,
            active: original,
            worker: None,
            draining: Vec::new(),
            version: super::VERSIONS[0].into(),
            client: "",
            receipt: session_path(),
            signal: None,
            last: None,
            failed: None,
        };
        Some(Connection {
            inner: Arc::new(Mutex::new(live)),
            shutdown: None,
            watcher: None,
        })
    }

    fn report(&mut self, state: &'static str) {
        let Some(path) = &self.receipt else { return };
        let worker = self.worker.as_ref().map(|w| w.process.id());
        if self.client.is_empty() || self.last == Some((worker, state)) {
            return;
        }
        let save = || -> io::Result<()> {
            let dir = path.parent().expect("sessions directory");
            fs::create_dir_all(dir)?;
            if !fs::symlink_metadata(dir)?.is_dir() {
                return Err(io::Error::other("invalid sessions directory"));
            }
            let mut tmp = tempfile::NamedTempFile::new_in(dir)?;
            writeln!(tmp, "{}", json!({"protocol":1,"tool":"linework","pid":std::process::id(),
                "client":self.client,"state":state,"worker":worker}))?;
            tmp.persist(path)?;
            Ok(())
        };
        if save().is_ok() {
            self.last = Some((worker, state));
        }
    }

    fn refresh(&mut self, client: &str) {
        if let Some(w) = &self.worker {
            let state = w.pending.lock().unwrap();
            // A serial writer must complete before a newer image can read
            // or write the same file. Keep a burst together for show batching.
            if state.calls.values().any(|(_, wait)| !*wait) {
                return;
            }
            if state.closed {
                drop(state);
                self.worker = None;
                self.active = self.original;
            }
        }
        let Some(id) = identity(&self.path) else {
            self.report("unavailable");
            return;
        };
        self.failed = None;
        if id == self.active {
            self.report("ready");
            return;
        }
        let replacement = if id == self.original {
            None
        } else {
            if self.path.canonicalize().ok().as_ref() != Some(&self.path) {
                self.report("rejected");
                return;
            }
            match Worker::open(&self.path, client, &self.version) {
                Ok(w) if identity(&self.path) == Some(id) => Some(w),
                _ => {
                    self.failed = Some((id, std::time::Instant::now()));
                    self.report("rejected");
                    eprintln!(
                        "Linework update incompatible or unavailable. Keeping the current server."
                    );
                    return;
                }
            }
        };
        if let Some(old) = std::mem::replace(&mut self.worker, replacement) {
            let mut pending = old.pending.lock().unwrap();
            if !pending.calls.is_empty() {
                pending.wake = self.signal.clone();
                drop(pending);
                self.draining.push(old);
            }
        }
        self.active = id;
        self.report("ready");
    }

    pub(super) fn forwarded(
        &mut self,
        message: &Value,
        line: &str,
        client: &str,
    ) -> io::Result<bool> {
        self.draining
            .retain(|w| !w.pending.lock().unwrap().calls.is_empty());
        match message["method"].as_str() {
            Some("initialize") => {
                if let Some(v) = message["params"]["protocolVersion"]
                    .as_str()
                    .filter(|v| super::VERSIONS.contains(v))
                {
                    self.version = v.into();
                }
            }
            Some("notifications/cancelled") => {
                let key = message["params"]["requestId"].to_string();
                return Ok(self
                    .draining
                    .iter_mut()
                    .chain(self.worker.iter_mut())
                    .any(|w| w.cancel(line, &key)));
            }
            Some("tools/call") if message.get("id").is_some() => {
                self.refresh(client);
                if let Some(worker) = &mut self.worker {
                    worker.submit(line, &message["id"], message["params"]["name"] == "wait")?;
                    return Ok(true);
                }
            }
            _ => {}
        }
        Ok(false)
    }
}
