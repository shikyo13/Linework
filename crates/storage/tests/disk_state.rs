//! Looking at a file on disk without reading it or getting in another program's way.
use linework_storage::{DiskState, Document};
use std::{fs, io};

#[test]
fn a_changed_replaced_or_missing_file_is_seen() -> io::Result<()> {
    let dir = tempfile::tempdir()?;
    let path = dir.path().join("a.txt");
    fs::write(&path, "one")?;
    let doc = Document::open(&path)?;
    assert!(doc.is_current(&DiskState::of(&path)?));
    fs::write(&path, "longer")?;
    let changed = DiskState::of(&path)?;
    assert!(!doc.is_current(&changed) && changed.exists() && changed.has_text());
    assert!(doc.reread(&path)?.is_current(&changed));
    // The same text in a new file under the old name.
    let other = dir.path().join("b.txt");
    fs::write(&other, "longer")?;
    fs::rename(&other, &path)?;
    assert_ne!(DiskState::of(&path)?, changed);
    fs::write(&path, "")?;
    assert!(!DiskState::of(&path)?.has_text());
    fs::remove_file(&path)?;
    assert!(!DiskState::of(&path)?.exists());
    Ok(())
}

#[cfg(windows)]
#[test]
fn a_file_another_program_keeps_to_itself_can_be_looked_at() -> io::Result<()> {
    use std::os::windows::fs::OpenOptionsExt;
    let dir = tempfile::tempdir()?;
    let path = dir.path().join("a.txt");
    fs::write(&path, "one")?;
    let doc = Document::open(&path)?;
    let _kept = fs::OpenOptions::new().read(true).write(true).share_mode(0).open(&path)?;
    assert!(doc.reread(&path).is_err());
    assert!(doc.is_current(&DiskState::of(&path)?));
    Ok(())
}

#[test]
fn an_encoding_chosen_by_hand_is_kept() -> io::Result<()> {
    let dir = tempfile::tempdir()?;
    let path = dir.path().join("a.txt");
    fs::write(&path, b"caf\x82")?;
    let doc = Document::open_as(&path, "cp437")?;
    fs::write(&path, b"caf\x82 cr\x8ame")?;
    let new = doc.reread(&path)?;
    assert_eq!(new.read(0, new.len() as usize)?, "café crème".as_bytes());
    assert_eq!(new.encoding_name(), doc.encoding_name());
    Ok(())
}

#[test]
fn a_file_that_is_unicode_now_is_read_as_such() -> io::Result<()> {
    let dir = tempfile::tempdir()?;
    let path = dir.path().join("a.txt");
    let marked: Vec<u8> = "\u{feff}café".encode_utf16().flat_map(u16::to_le_bytes).collect();
    for (encoding, start) in [("UTF-16LE", &b"c\0"[..]), ("windows-1252", b"caf\xe9"), ("cp437", b"caf\x82"), ("UTF-8", b"caf")] {
        fs::write(&path, start)?;
        let chosen = Document::open_as(&path, encoding)?;
        for now in ["café".as_bytes(), "\u{feff}café".as_bytes(), &marked] {
            fs::write(&path, now)?;
            let new = chosen.reread(&path)?;
            assert_eq!(new.read(0, new.len() as usize)?, "café".as_bytes(), "{encoding}, then {now:?}");
        }
    }
    // Plain letters fit the encoding that was chosen, except for one that takes two bytes for each.
    fs::write(&path, b"caf\xe9")?;
    let latin = Document::open_as(&path, "windows-1252")?;
    fs::write(&path, "plain")?;
    assert_eq!(latin.reread(&path)?.encoding_name(), "windows-1252");
    fs::write(&path, b"c\0")?;
    let wide = Document::open_as(&path, "UTF-16LE")?;
    fs::write(&path, "even")?;
    let new = wide.reread(&path)?;
    assert_eq!(new.read(0, new.len() as usize)?, b"even");
    Ok(())
}
