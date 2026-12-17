//! Subscribe to the parent directory. Recheck the pinned image after every
//! subscription, including recovery, so a missed rename cannot strand a client.
#[cfg(any(windows, target_os = "macos"))]
use std::{
    io,
    sync::{Arc, Mutex},
};
use std::{path::Path, sync::mpsc, thread, time::Duration};

pub(super) struct Watch {
    task: Option<thread::JoinHandle<()>>,
    #[cfg(any(windows, target_os = "macos"))]
    control: Arc<Mutex<Control>>,
}

#[cfg(any(windows, target_os = "macos"))]
#[derive(Default)]
struct Control {
    stopping: bool,
    active: Option<Arc<sys::Stop>>,
}

impl Watch {
    #[cfg(any(windows, target_os = "macos"))]
    pub(super) fn new(file: &Path, changed: impl FnMut() + Send + 'static) -> Self {
        Self::start(file, changed, sys::Source::wait)
    }

    #[cfg(any(windows, target_os = "macos"))]
    fn start(
        file: &Path,
        mut changed: impl FnMut() + Send + 'static,
        mut wait: impl FnMut(&mut sys::Source, &sys::Stop) -> io::Result<bool> + Send + 'static,
    ) -> Self {
        let control = Arc::new(Mutex::new(Control::default()));
        let shared = control.clone();
        let file = file.to_owned();
        let task = thread::Builder::new()
            .name("image-events".into())
            .spawn(move || {
                let Some(dir) = file.parent() else { return };
                let mut failures = 0u32;
                loop {
                    if shared.lock().unwrap().stopping {
                        return;
                    }
                    let result = sys::arm(dir).and_then(|(mut source, stop)| {
                        let stop = Arc::new(stop);
                        {
                            let mut state = shared.lock().unwrap();
                            if state.stopping {
                                return Ok(());
                            }
                            state.active = Some(stop.clone());
                        }
                        loop {
                            #[cfg(windows)]
                            if !stop.ready(&file)? {
                                return Ok(());
                            }
                            changed();
                            if !wait(&mut source, &stop)? {
                                return Ok(());
                            }
                            if shared.lock().unwrap().stopping {
                                return Ok(());
                            }
                            failures = 0;
                        }
                    });
                    let Err(error) = result else { return };
                    {
                        let mut state = shared.lock().unwrap();
                        state.active = None;
                        if state.stopping {
                            return;
                        }
                    }
                    if failures == 0 {
                        eprintln!("Image watcher unavailable, retrying: {error}");
                    }
                    // No timer in the healthy path. Also reconcile on retries when
                    // a volume does not support notifications. Drop interrupts backoff.
                    changed();
                    thread::park_timeout(Duration::from_millis(250 << failures.min(7)));
                    failures = failures.saturating_add(1);
                }
            });
        let task = task
            .map_err(|e| eprintln!("Image watcher thread unavailable: {e}"))
            .ok();
        Self { task, control }
    }

    #[cfg(not(any(windows, target_os = "macos")))]
    pub(super) fn new(_: &Path, _: impl FnMut() + Send + 'static) -> Self {
        Self { task: None }
    }

    pub(super) fn recv<T>(
        &self,
        rx: &mpsc::Receiver<T>,
        fallback: T,
    ) -> Result<T, mpsc::RecvError> {
        if self.task.is_some() {
            return rx.recv();
        }
        // Preserve idle checks on unsupported targets or if no thread could start.
        match rx.recv_timeout(Duration::from_secs(2)) {
            Ok(item) => Ok(item),
            Err(mpsc::RecvTimeoutError::Timeout) => Ok(fallback),
            Err(mpsc::RecvTimeoutError::Disconnected) => Err(mpsc::RecvError),
        }
    }
}

#[cfg(any(windows, target_os = "macos"))]
impl Drop for Watch {
    fn drop(&mut self) {
        {
            let mut state = self.control.lock().unwrap();
            state.stopping = true;
            if let Some(stop) = &state.active {
                stop.signal();
            }
        }
        if let Some(task) = self.task.take() {
            task.thread().unpark();
            let _ = task.join();
        }
    }
}

#[cfg(windows)]
mod sys {
    use super::*;
    use std::{
        os::windows::{
            ffi::OsStrExt,
            io::{AsRawHandle, FromRawHandle, OwnedHandle},
        },
        ptr,
    };
    use windows_sys::Win32::{
        Foundation::INVALID_HANDLE_VALUE,
        Storage::FileSystem::{
            FindCloseChangeNotification, FindFirstChangeNotificationW, FindNextChangeNotification,
            FILE_NOTIFY_CHANGE_FILE_NAME, FILE_NOTIFY_CHANGE_LAST_WRITE,
        },
        System::Threading::{SetEvent, WaitForMultipleObjects},
    };
    #[link(name = "kernel32")]
    unsafe extern "system" {
        fn CreateEventW(
            attributes: *const std::ffi::c_void,
            manual: i32,
            initial: i32,
            name: *const u16,
        ) -> *mut std::ffi::c_void;
    }
    pub struct Stop(OwnedHandle);
    pub struct Source(*mut std::ffi::c_void);
    impl Drop for Source {
        fn drop(&mut self) {
            // SAFETY: the watcher exclusively owns this FindFirstChangeNotification handle.
            unsafe {
                FindCloseChangeNotification(self.0);
            }
        }
    }
    impl Stop {
        // A creation notification can precede CopyFile closing its destination.
        // Back off only on a sharing violation. An atomic rename needs no delay.
        fn writing(path: &Path) -> bool {
            use std::os::windows::fs::OpenOptionsExt;
            matches!(std::fs::File::options()
                .read(true)
                .share_mode(5) // FILE_SHARE_READ | FILE_SHARE_DELETE
                .custom_flags(0x00200000) // FILE_FLAG_OPEN_REPARSE_POINT
                .open(path), Err(e) if e.raw_os_error() == Some(32))
        }
        pub fn ready(&self, image: &Path) -> io::Result<bool> {
            for delay in [8, 16, 32, 64, 128, 256, 512, 1024] {
                if !Self::writing(image) {
                    return Ok(true);
                }
                let event = self.0.as_raw_handle();
                // SAFETY: the owned shutdown event stays live until this thread exits.
                match unsafe { WaitForMultipleObjects(1, &event, 0, delay) } {
                    0 => return Ok(false),
                    258 => {}
                    _ => return Err(io::Error::last_os_error()),
                }
            }
            if Self::writing(image) {
                return Err(io::Error::new(
                    io::ErrorKind::WouldBlock,
                    "image still being installed",
                ));
            }
            Ok(true)
        }
        pub fn signal(&self) {
            // SAFETY: Stop owns a live event until the waiter has joined.
            unsafe {
                SetEvent(self.0.as_raw_handle());
            }
        }
    }
    pub fn arm(dir: &Path) -> io::Result<(Source, Stop)> {
        let name: Vec<u16> = dir.as_os_str().encode_wide().chain([0]).collect();
        // SAFETY: the path is nul terminated and no security or name pointer is passed.
        unsafe {
            let event = CreateEventW(ptr::null(), 1, 0, ptr::null());
            if event.is_null() {
                return Err(io::Error::last_os_error());
            }
            let stop = Stop(OwnedHandle::from_raw_handle(event));
            let mask = FILE_NOTIFY_CHANGE_FILE_NAME | FILE_NOTIFY_CHANGE_LAST_WRITE;
            let h = FindFirstChangeNotificationW(name.as_ptr(), 0, mask);
            if h == INVALID_HANDLE_VALUE {
                return Err(io::Error::last_os_error());
            }
            Ok((Source(h), stop))
        }
    }
    impl Source {
        pub fn wait(&mut self, stop: &Stop) -> io::Result<bool> {
            let handles = [stop.0.as_raw_handle(), self.0];
            // SAFETY: both handles stay owned through the wait and re-arm.
            unsafe {
                match WaitForMultipleObjects(2, handles.as_ptr(), 0, u32::MAX) {
                    0 => Ok(false),
                    1 if FindNextChangeNotification(handles[1]) != 0 => Ok(true),
                    _ => Err(io::Error::last_os_error()),
                }
            }
        }
    }
}

#[cfg(target_os = "macos")]
mod sys {
    use super::*;
    use std::{
        fs::File,
        os::fd::{AsRawFd, FromRawFd, OwnedFd},
        ptr,
    };
    #[repr(C)]
    #[derive(Clone, Copy, Default)]
    struct Event {
        id: u64,
        filter: i16,
        flags: u16,
        fflags: u32,
        data: i64,
        udata: u64,
        ext: [u64; 2],
    }
    unsafe extern "C" {
        fn kqueue() -> i32;
        fn kevent64(
            kq: i32,
            changes: *const Event,
            n: i32,
            out: *mut Event,
            capacity: i32,
            flags: u32,
            timeout: *const std::ffi::c_void,
        ) -> i32;
    }
    const USER: i16 = -10;
    const VNODE: i16 = -4;
    const ADD_CLEAR: u16 = 0x21;
    pub struct Source(File);
    pub struct Stop(OwnedFd);
    impl Stop {
        fn post(&self, ev: &[Event]) -> io::Result<()> {
            // SAFETY: ev uses Darwin kevent64_s layout, and kq is owned.
            loop {
                if unsafe {
                    kevent64(
                        self.0.as_raw_fd(),
                        ev.as_ptr(),
                        ev.len() as i32,
                        ptr::null_mut(),
                        0,
                        0,
                        ptr::null(),
                    )
                } < 0
                {
                    let e = io::Error::last_os_error();
                    if e.kind() == io::ErrorKind::Interrupted {
                        continue;
                    }
                    return Err(e);
                }
                return Ok(());
            }
        }
        pub fn signal(&self) {
            let _ = self.post(&[Event {
                id: 1,
                filter: USER,
                fflags: 0x01000000,
                ..Default::default()
            }]);
        }
    }
    pub fn arm(dir: &Path) -> io::Result<(Source, Stop)> {
        let folder = File::open(dir)?;
        // SAFETY: on success kqueue returns a fresh descriptor with sole ownership.
        let fd = unsafe { kqueue() };
        if fd < 0 {
            return Err(io::Error::last_os_error());
        }
        // SAFETY: exactly one owner takes the validated descriptor.
        let stop = Stop(unsafe { OwnedFd::from_raw_fd(fd) });
        stop.post(&[
            Event {
                id: folder.as_raw_fd() as u64,
                filter: VNODE,
                flags: ADD_CLEAR,
                fflags: 0x63,
                ..Default::default()
            },
            Event {
                id: 1,
                filter: USER,
                flags: ADD_CLEAR,
                ..Default::default()
            },
        ])?;
        Ok((Source(folder), stop))
    }
    impl Source {
        pub fn wait(&mut self, stop: &Stop) -> io::Result<bool> {
            let mut event = Event::default();
            loop {
                // SAFETY: queue and directory stay open. Output capacity is one event.
                let rc = unsafe {
                    kevent64(
                        stop.0.as_raw_fd(),
                        ptr::null(),
                        0,
                        &mut event,
                        1,
                        0,
                        ptr::null(),
                    )
                };
                if rc > 0 {
                    if event.filter == USER && event.id == 1 {
                        return Ok(false);
                    }
                    // A renamed directory stays open but no longer names our install path.
                    if event.filter != VNODE
                        || event.id != self.0.as_raw_fd() as u64
                        || event.flags & 0xc000 != 0 // EV_ERROR | EV_EOF
                        || event.fflags & 0x61 != 0
                    // NOTE_DELETE | NOTE_RENAME | NOTE_REVOKE
                    {
                        return Err(io::Error::other("install directory watch invalidated"));
                    }
                    return Ok(true);
                }
                let e = io::Error::last_os_error();
                if e.kind() != io::ErrorKind::Interrupted {
                    return Err(e);
                }
            }
        }
    }
}

#[cfg(all(test, any(windows, target_os = "macos")))]
mod tests {
    use super::*;

    #[test]
    fn retries_missing_directory_and_lost_subscription() {
        let tmp = tempfile::tempdir().unwrap();
        let folder = tmp.path().join("later");
        let image = folder.join("image");
        let marker = image.clone();
        let (changes, seen) = mpsc::channel();
        let (armed, attempts) = mpsc::channel();
        let mut attempt = 0;
        let watch = Watch::start(
            &image,
            move || {
                let _ = changes.send(marker.exists());
            },
            move |source, stop| {
                attempt += 1;
                let _ = armed.send(attempt);
                if attempt == 1 {
                    return Err(io::Error::other("injected subscription loss"));
                }
                source.wait(stop)
            },
        );
        let limit = Duration::from_secs(4);
        // The first subscription fails because its parent is absent.
        assert!(!seen.recv_timeout(limit).unwrap());
        std::fs::create_dir(&folder).unwrap();
        assert_eq!(attempts.recv_timeout(limit).unwrap(), 1);
        assert_eq!(attempts.recv_timeout(limit).unwrap(), 2);
        while seen.try_recv().is_ok() {}
        std::fs::File::create(&image).unwrap();
        assert!(seen.recv_timeout(limit).unwrap());
        drop(watch);
    }
}
