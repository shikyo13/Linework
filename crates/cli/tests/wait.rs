//! lw wait ends the moment its condition is met, and only then.

use std::{
    io::Write,
    path::PathBuf,
    process::{Command, Stdio},
    time::{Duration, Instant},
};

/// A folder of its own under the system's temporary folder, removed when dropped.
struct Folder(PathBuf);

impl Folder {
    fn new(name: &str) -> Self {
        let path = std::env::temp_dir().join(format!("lw-wait-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&path);
        std::fs::create_dir_all(&path).unwrap();
        Self(path)
    }
}

impl Drop for Folder {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

fn lw(folder: &Folder, arguments: &[&str]) -> std::process::Child {
    Command::new(env!("CARGO_BIN_EXE_lw")).args(arguments).current_dir(&folder.0).stdin(Stdio::null()).stdout(Stdio::piped()).stderr(Stdio::piped()).spawn().unwrap()
}

#[test]
fn a_new_matching_line_ends_the_wait_and_old_lines_do_not() {
    let folder = Folder::new("line");
    let log = folder.0.join("app.log");
    std::fs::write(&log, "old ready\n").unwrap();
    let child = lw(&folder, &["wait", "--line", "ready", "--log", "app.log", "--timeout", "30"]);
    std::thread::sleep(Duration::from_millis(500));
    // Written through a handle kept open, as a running program writes its log.
    let mut writer = std::fs::OpenOptions::new().append(true).open(&log).unwrap();
    writer.write_all(b"starting\nserver re").unwrap();
    writer.flush().unwrap();
    std::thread::sleep(Duration::from_millis(300));
    writer.write_all(b"ady\nafter\n").unwrap();
    writer.flush().unwrap();
    let written = Instant::now();
    let output = child.wait_with_output().unwrap();
    assert!(written.elapsed() < Duration::from_secs(5), "took {:?}", written.elapsed());
    assert_eq!(output.status.code(), Some(0), "{}", String::from_utf8_lossy(&output.stderr));
    assert_eq!(String::from_utf8_lossy(&output.stdout), "2-starting\n3:server ready\n");
}

#[test]
fn a_process_end_gives_its_exit_code() {
    let folder = Folder::new("pid");
    let process = Command::new("cmd").args(["/c", "ping -n 2 127.0.0.1 >nul & exit 3"]).stdout(Stdio::null()).spawn().unwrap();
    let pid = process.id().to_string();
    let output = lw(&folder, &["wait", "--pid", &pid, "--timeout", "30"]).wait_with_output().unwrap();
    assert_eq!(output.status.code(), Some(0));
    assert_eq!(String::from_utf8_lossy(&output.stdout), format!("process {pid} ended, exit code 3\n"));
}

#[test]
fn nothing_happening_runs_out_the_time() {
    let folder = Folder::new("timeout");
    let began = Instant::now();
    let output = lw(&folder, &["wait", "--change", "never.txt", "--timeout", "300ms"]).wait_with_output().unwrap();
    assert_eq!(output.status.code(), Some(1));
    assert!(began.elapsed() >= Duration::from_millis(300));
    assert!(String::from_utf8_lossy(&output.stderr).contains("nothing happened"));
}
