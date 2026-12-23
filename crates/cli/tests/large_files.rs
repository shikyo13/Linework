//! Text files over 16 MiB in a folder, which are searched in pieces by several
//! threads: line numbers, offsets and the end of the search must be those of
//! the whole file.

mod folder;

use folder::{lw, Folder};

const MIB: usize = 1 << 20;

/// Lines of uneven length, one of them longer than two pieces, without a line
/// end after the last. Returns the text and "line:offset:needle" for each line with one.
fn text() -> (Vec<u8>, Vec<String>) {
    let (mut text, mut needles) = (Vec::new(), Vec::new());
    let mut line = 0;
    while text.len() < 26 * MIB {
        line += 1;
        let filler = if line == 50_000 { 9 * MIB } else { line % 97 };
        text.extend(format!("{line} ").into_bytes());
        text.resize(text.len() + filler, b'x');
        if line % 1000 == 0 {
            needles.push(format!("{line}:{}:needle", text.len()));
            text.extend(b"needle");
        }
        text.push(b'\n');
    }
    needles.push(format!("{}:{}:needle", line + 1, text.len()));
    text.extend(b"needle");
    (text, needles)
}

/// Exit code and lines printed for a search of the whole folder, without the file's name.
fn search(folder: &Folder, options: &[&str]) -> (Option<i32>, Vec<String>) {
    let output = lw(&folder.0, &[options, &["."]].concat());
    let printed = String::from_utf8(output.stdout).unwrap();
    (output.status.code(), printed.lines().map(|line| line.trim_start_matches("./").trim_start_matches("large.txt:").to_owned()).collect())
}

#[test]
fn lines_are_numbered_through_the_pieces() {
    let folder = Folder::new("pieces");
    let (text, needles) = text();
    std::fs::write(folder.0.join("large.txt"), text).unwrap();
    assert_eq!(search(&folder, &["-c", "needle"]), (Some(0), vec![needles.len().to_string()]));
    assert_eq!(search(&folder, &["-n", "-b", "-o", "needle"]), (Some(0), needles));
    assert_eq!(search(&folder, &["-l", "needle"]), (Some(0), vec!["large.txt".to_owned()]));
    assert_eq!(search(&folder, &["-q", "nowhere"]), (Some(1), vec![]));
}

#[test]
fn several_large_files_each_keep_their_own_lines() {
    use std::{ffi::OsString, os::windows::ffi::OsStringExt};
    const LONE_SURROGATE: u16 = 0xD800;
    let folder = Folder::new("pieces-several");
    // The second starts with ten more lines, one of them a match.
    let (text, needles) = text();
    let more = [b"needle\n".as_slice(), &b"\n".repeat(9), &text].concat();
    let moved = needles.iter().map(|needle| {
        let mut parts = needle.split(':').map(|part| part.parse::<usize>());
        let (Some(Ok(line)), Some(Ok(offset))) = (parts.next(), parts.next()) else { panic!("{needle}") };
        format!("b.txt:{}:{}:needle", line + 10, offset + more.len() - text.len())
    });
    let wanted: Vec<_> = needles.iter().map(|needle| format!("a.txt:{needle}")).chain(["b.txt:1:0:needle".to_owned()]).chain(moved).collect();
    std::fs::write(folder.0.join("a.txt"), &text).unwrap();
    std::fs::write(folder.0.join("b.txt"), &more).unwrap();
    assert_eq!(search(&folder, &["-n", "-b", "-o", "needle"]), (Some(0), wanted));
    // A name that is not valid Unicode can only be printed changed, but the file is searched.
    let name = OsString::from_wide(&[u16::from(b'c'), LONE_SURROGATE]);
    std::fs::write(folder.0.join(name), &text).unwrap();
    let (code, counts) = search(&folder, &["-c", "needle"]);
    assert_eq!((code, counts.len()), (Some(0), 3), "{counts:?}");
    assert!(counts[2].ends_with(&format!(":{}", needles.len())), "{counts:?}");
}

#[test]
fn a_zero_byte_ends_the_search_of_every_later_piece() {
    let folder = Folder::new("pieces-zero");
    let (mut text, mut needles) = text();
    let zero = 21 * MIB;
    text[zero] = 0;
    std::fs::write(folder.0.join("large.txt"), &text).unwrap();
    let last_line = text[..zero].iter().rposition(|&byte| byte == b'\n').unwrap();
    needles.retain(|needle| needle.split(':').nth(1).unwrap().parse::<usize>().unwrap() < last_line);
    needles.push(format!("WARNING: stopped searching binary file after match (found \"\\0\" byte around offset {zero})"));
    let (code, printed) = search(&folder, &["-n", "-b", "-o", "needle"]);
    assert_eq!((code, printed.len()), (Some(0), needles.len()));
    assert!(printed.iter().zip(&needles).all(|(got, wanted)| got.trim_start() == wanted), "{:?}", printed.last());
    // Such a file is not counted, whatever was found before the zero byte.
    for options in [&["-c", "needle"][..], &["--files-without-match", "needle"], &["-q", "-c", "needle"]] {
        let (code, printed) = search(&folder, options);
        assert_eq!((code, printed.len()), (Some(1), 0), "{options:?}");
    }
}
