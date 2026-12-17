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
        let file = fs::File::open(path).ok()?;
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
                    let waiting = pending.lock().unwrap().calls.remove(&reply.id.to_string());
                    if waiting.is_some() && send(&line).is_err() {
                        break;
                    }
                }
                let mut state = pending.lock().unwrap();
                state.closed = true;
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
        state.calls.remove(key);
        drop(state);
        let _ = self.write(line);
        true
    }
}

pub(super) struct Live {
    path: PathBuf,
    original: Identity,
    active: Identity,
    worker: Option<Worker>,
    // An older generation can still own a wait, never new commands.
    draining: Vec<Worker>,
    version: String,
}

impl Live {
    pub(super) fn installed() -> Option<Self> {
        if env::args_os().nth(2).as_deref() == Some(std::ffi::OsStr::new("--worker-v1")) {
            return None;
        }
        // Pin the resolved executable selected at launch. Never consult the
        // project, PATH, a request argument, or a replacement symlink.
        let path = env::current_exe().ok()?.canonicalize().ok()?;
        let original = identity(&path)?;
        Some(Self {
            path,
            original,
            active: original,
            worker: None,
            draining: Vec::new(),
            version: super::VERSIONS[0].into(),
        })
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
            return;
        };
        if id == self.active {
            return;
        }
        let replacement = if id == self.original {
            None
        } else {
            if self.path.canonicalize().ok().as_ref() != Some(&self.path) {
                return;
            }
            match Worker::open(&self.path, client, &self.version) {
                Ok(w) if identity(&self.path) == Some(id) => Some(w),
                _ => {
                    eprintln!(
                        "Linework update incompatible or unavailable. Keeping the current server."
                    );
                    return;
                }
            }
        };
        if let Some(old) = std::mem::replace(&mut self.worker, replacement) {
            if !old.pending.lock().unwrap().calls.is_empty() {
                self.draining.push(old);
            }
        }
        self.active = id;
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
