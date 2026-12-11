//! Files that end part-way through a character, searched with `-E`: the run
//! ends, and the whole lines before the end are still found.

use std::{
    path::{Path, PathBuf},
    process::{Command, Output, Stdio},
    time::{Duration, Instant},
};

/// A folder of its own under the system's temporary folder, removed when dropped.
struct Folder(PathBuf);

impl Folder {
    fn new(name: &str) -> Self {
        let path = std::env::temp_dir().join(format!("lw-cut-short-{name}-{}", std::process::id()));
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

/// Runs `lw` in `folder`, and fails if it has not ended in a minute: a walk
/// that loses a thread waits for ever.
fn lw(folder: &Path, arguments: &[&str]) -> Output {
    let mut child = Command::new(env!("CARGO_BIN_EXE_lw"))
        .args(arguments)
        .current_dir(folder)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    let began = Instant::now();
    while child.try_wait().unwrap().is_none() {
        if began.elapsed() > Duration::from_secs(60) {
            child.kill().unwrap();
            let output = child.wait_with_output().unwrap();
            panic!("lw {arguments:?} did not end: {}", String::from_utf8_lossy(&output.stderr));
        }
        std::thread::sleep(Duration::from_millis(10));
    }
    child.wait_with_output().unwrap()
}

/// "needle" on a line of its own in UTF-16, then one byte of a character that never ends.
fn cut_short(big_endian: bool) -> Vec<u8> {
    let mut bytes: Vec<u8> = "needle\n".encode_utf16().flat_map(|unit| if big_endian { unit.to_be_bytes() } else { unit.to_le_bytes() }).collect();
    bytes.push(b'x');
    bytes
}

fn whole(big_endian: bool) -> Vec<u8> {
    let mut bytes = cut_short(big_endian);
    bytes.pop();
    bytes
}

#[test]
fn a_file_cut_short_is_searched_to_its_end() {
    for (label, big_endian) in [("utf-16le", false), ("utf-16be", true)] {
        let folder = Folder::new(&format!("file-{label}"));
        std::fs::write(folder.0.join("odd.txt"), cut_short(big_endian)).unwrap();
        let output = lw(&folder.0, &["-c", "-E", label, "-e", "needle", "odd.txt"]);
        assert_eq!(output.status.code(), Some(0), "{label}: {}", String::from_utf8_lossy(&output.stderr));
        assert_eq!(String::from_utf8_lossy(&output.stdout).trim(), "1", "{label}");
    }
}

#[test]
fn a_folder_holding_a_file_cut_short_is_walked_to_its_end() {
    for (label, big_endian) in [("utf-16le", false), ("utf-16be", true)] {
        let folder = Folder::new(&format!("walk-{label}"));
        std::fs::create_dir(folder.0.join("below")).unwrap();
        std::fs::write(folder.0.join("odd.txt"), cut_short(big_endian)).unwrap();
        std::fs::write(folder.0.join("below").join("odd.txt"), cut_short(big_endian)).unwrap();
        std::fs::write(folder.0.join("even.txt"), whole(big_endian)).unwrap();
        let output = lw(&folder.0, &["-c", "--sort", "path", "-E", label, "-e", "needle", "."]);
        assert_eq!(output.status.code(), Some(0), "{label}: {}", String::from_utf8_lossy(&output.stderr));
        let mut counted: Vec<String> = String::from_utf8_lossy(&output.stdout).lines().map(|line| line.replace('\\', "/")).collect();
        counted.sort();
        let counted: Vec<&str> = counted.iter().map(|line| line.trim_start_matches("./")).collect();
        assert_eq!(counted, ["below/odd.txt:1", "even.txt:1", "odd.txt:1"], "{label}");
    }
}
