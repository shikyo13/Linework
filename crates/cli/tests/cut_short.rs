//! Files that end part-way through a character, searched with `-E`: the run
//! ends, and the whole lines before the end are still found.

mod folder;

use folder::{lw, Folder};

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
