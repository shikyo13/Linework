use linework_storage::read_bytes_at;
use std::io::{ErrorKind, Write};

#[test]
fn raw_range_requires_every_byte_and_rejects_overflow() {
    let mut file = tempfile::tempfile().unwrap();
    file.write_all(b"\xff\0abc").unwrap();
    let mut out = [0; 3];
    read_bytes_at(&file, 1, &mut out).unwrap();
    assert_eq!(&out, b"\0ab");
    read_bytes_at(&file, 5, &mut []).unwrap();
    let short = read_bytes_at(&file, 3, &mut out).unwrap_err();
    assert_eq!(short.kind(), ErrorKind::UnexpectedEof);
    assert!(read_bytes_at(&file, u64::MAX, &mut out).is_err());
}

#[cfg(windows)]
#[test]
fn count_links_to_the_open_file() {
    use linework_storage::hard_link_count;
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("original");
    let file = std::fs::File::create_new(&path).unwrap();
    assert_eq!(hard_link_count(&file).unwrap(), 1);
    std::fs::hard_link(path, dir.path().join("other")).unwrap();
    assert_eq!(hard_link_count(&file).unwrap(), 2);
}
