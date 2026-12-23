//! Read a given list of files and hand each to the caller as it is read.
//!
//! For a caller that has its own list of files, from any number of folders,
//! and wants results while the search runs and a way to stop it. `sweep`
//! searches a folder to its end instead and gathers what is printed.
use crate::{
    crew,
    read::{self, Reached, Reader},
    turns::{Turns, LARGE},
};
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering};

pub use crate::read::text;

/// The files to read, by number. Asked from the reading threads.
pub trait Files: Sync {
    fn len(&self) -> usize;

    fn is_empty(&self) -> bool {
        self.len() == 0
    }

    /// Appends the absolute path of file `i`, without a final zero, to `into`,
    /// which is empty, and returns the file's size. A size that is out of date
    /// costs time but never changes what is read.
    fn path(&self, i: usize, into: &mut Vec<u16>) -> u64;
}

/// What reading one file gave.
#[derive(Clone, Copy, Debug)]
pub enum Read<'a> {
    /// Its bytes: all of them when `complete`, otherwise a head that holds a
    /// zero byte. `text` turns them into the text to search.
    Bytes { bytes: &'a [u8], complete: bool },
    /// It is over 16 MiB and was left to the caller, as `Options::leave_large` asks.
    Large,
    /// It could not be read, with Windows' error code.
    Failed(u32),
}

/// How the files are read.
#[derive(Clone, Copy, Debug, Default)]
pub struct Options {
    /// The most threads to use; 0 for as many as suit reading.
    pub threads: usize,
    /// Read a file whose head holds a zero byte to its end too.
    pub whole: bool,
    /// Give a file over 16 MiB as `Read::Large` instead of its bytes, so that it
    /// is never in memory whole. Without `whole`, one with a zero byte in its
    /// head still comes as that head: the ones left all look like text.
    pub leave_large: bool,
}

/// How far a search is, readable from any thread while it runs.
#[derive(Debug, Default)]
pub struct Progress {
    /// Files done with, the ones that could not be read included.
    pub files: AtomicU64,
    /// Bytes read, counted while a large file is still being read.
    pub bytes: AtomicU64,
}

/// What a search did in all.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Totals {
    /// Files handed to `visit`, the ones that could not be read included.
    pub files: u64,
    pub failed: u64,
}

/// Reads `files` on several threads and calls `visit` with each file's number
/// and bytes on the thread that read it. Files are started in the order of the
/// list and may finish in any order. A visit must not wait for that of another
/// file: only so many files over 16 MiB are in memory at once, and the one it
/// waits for may be waiting for this one to go.
///
/// Once `stop` is set no further file is started and one being read is given up
/// without a visit. A thread that has just looked at `stop` may still begin one
/// visit. The call returns when the visits under way have ended.
pub fn stream(files: &dyn Files, options: Options, stop: &AtomicBool, progress: &Progress, visit: &(dyn Fn(usize, Read<'_>) + Sync)) -> Totals {
    let Options { threads, whole, leave_large } = options;
    let count = files.len();
    let threads = if threads == 0 { crew::reading_threads() } else { threads };
    let leave_over = if leave_large { LARGE } else { u64::MAX };
    let reader = Reader { whole, sizes_fresh: false, leave_over, stop, bytes: &progress.bytes, turns: Turns::new(options.threads) };
    let next = AtomicUsize::new(0);
    let parts = crew::run(threads.min(count), |member| {
        let mut totals = Totals::default();
        let (mut path, mut content) = (Vec::new(), Vec::new());
        while !stop.load(Ordering::Relaxed) && !member.abandoned() {
            let i = next.fetch_add(1, Ordering::Relaxed);
            if i >= count {
                break;
            }
            member.found_work();
            path.clear();
            let size = files.path(i, &mut path);
            path.push(0);
            let reached = reader.file(&path, size, &mut content);
            if stop.load(Ordering::Relaxed) {
                break;
            }
            let read = match &reached {
                Ok(Reached::End { .. }) => Read::Bytes { bytes: &content, complete: true },
                Ok(Reached::Head) => Read::Bytes { bytes: &content, complete: false },
                Ok(Reached::Large(_)) => Read::Large,
                Ok(Reached::Stopped) => break,
                Err(code) => {
                    totals.failed += 1;
                    Read::Failed(*code)
                }
            };
            visit(i, read);
            totals.files += 1;
            progress.files.fetch_add(1, Ordering::Relaxed);
            read::release(reached, &mut content);
        }
        totals
    });
    parts.into_iter().fold(Totals::default(), |all, part| Totals { files: all.files + part.files, failed: all.failed + part.failed })
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::{
        os::windows::ffi::OsStrExt,
        path::PathBuf,
        sync::Mutex,
        time::{Duration, Instant},
    };

    /// Files with the size each is said to have.
    struct Listed(Vec<(PathBuf, u64)>);

    impl Files for Listed {
        fn len(&self) -> usize {
            self.0.len()
        }
        fn path(&self, i: usize, into: &mut Vec<u16>) -> u64 {
            into.extend(self.0[i].0.as_os_str().encode_wide());
            self.0[i].1
        }
    }

    /// Two folders of files, removed when the test ends.
    struct Folders([PathBuf; 2]);

    impl Folders {
        fn new(test: &str) -> Self {
            let folder = |n: u32| std::env::temp_dir().join(format!("linework-stream-{test}-{n}-{}", std::process::id()));
            let folders = Self([folder(1), folder(2)]);
            folders.0.iter().for_each(|folder| std::fs::create_dir_all(folder).unwrap());
            folders
        }
        fn write(&self, folder: usize, name: &str, bytes: &[u8]) -> PathBuf {
            let path = self.0[folder].join(name);
            std::fs::write(&path, bytes).unwrap();
            path
        }
    }

    impl Drop for Folders {
        fn drop(&mut self) {
            self.0.iter().for_each(|folder| drop(std::fs::remove_dir_all(folder)));
        }
    }

    #[test]
    fn files_of_several_folders_come_whole_whatever_size_was_listed() {
        let folders = Folders::new("sizes");
        let long: Vec<u8> = (0..300_000u32).flat_map(|n| format!("line {n}\n").into_bytes()).collect();
        let mut wanted = Vec::new();
        let mut listed = Vec::new();
        for (i, bytes) in [&b""[..], b"one line", &long, &long[..70_000]].into_iter().enumerate() {
            for (j, said) in [bytes.len() as u64, 0, 100_000, bytes.len() as u64 + 5].into_iter().enumerate() {
                listed.push((folders.write(j % 2, &format!("{i}-{j}.txt"), bytes), said));
                wanted.push(bytes.to_vec());
            }
        }
        listed.push((folders.0[1].join("not there.txt"), 10));
        let (got, progress) = (Mutex::new(vec![None; listed.len()]), Progress::default());
        let totals = stream(&Listed(listed), Options::default(), &AtomicBool::new(false), &progress, &|i, read| {
            let read = match read {
                Read::Bytes { bytes, complete } => Ok((bytes.to_vec(), complete)),
                Read::Large => panic!("left to the caller"),
                Read::Failed(code) => Err(code),
            };
            assert!(got.lock().unwrap()[i].replace(read).is_none(), "a file came twice");
        });
        let got = got.into_inner().unwrap();
        for (got, wanted) in got.iter().zip(&wanted) {
            assert!(got.as_ref().unwrap().as_ref().unwrap() == &(wanted.clone(), true));
        }
        const FILE_NOT_FOUND: u32 = 2;
        assert_eq!(got.last().unwrap(), &Some(Err(FILE_NOT_FOUND)));
        assert_eq!(totals, Totals { files: wanted.len() as u64 + 1, failed: 1 });
        assert_eq!(progress.files.into_inner(), totals.files);
        assert_eq!(progress.bytes.into_inner(), wanted.iter().map(|w| w.len() as u64).sum::<u64>());
    }

    #[test]
    fn a_large_file_with_an_early_zero_byte_is_read_whole_only_when_asked() {
        let folders = Folders::new("binary");
        let mut bytes = vec![b'a'; 200_000];
        bytes[1000] = 0;
        let listed = Listed(vec![(folders.write(0, "binary", &bytes), 200_000)]);
        for whole in [false, true] {
            stream(&listed, Options { whole, ..Options::default() }, &AtomicBool::new(false), &Progress::default(), &|_, read| {
                let Read::Bytes { bytes, complete } = read else { panic!("not read") };
                assert_eq!((complete, bytes.len() == 200_000), (whole, whole));
                assert!(text(bytes, complete).is_none());
            });
        }
    }

    #[test]
    fn large_files_that_look_like_text_are_left_to_the_caller_when_asked() {
        const LARGE: usize = crate::turns::LARGE as usize;
        let folders = Folders::new("large");
        let text = vec![b'a'; LARGE + 1];
        let mut binary = text.clone();
        binary[1000] = 0;
        let listed = [
            (folders.write(0, "text", &text), text.len() as u64),
            (folders.write(1, "grown", &text), 10),
            (folders.write(0, "binary", &binary), binary.len() as u64),
            (folders.write(1, "at the limit", &text[..LARGE]), LARGE as u64),
            (folders.write(0, "shrunk", b"short"), text.len() as u64),
            (folders.write(1, "shrunk to more than a head", &text[..100_000]), text.len() as u64),
            (folders.write(0, "said to be larger than memory", &text[..100_000]), 1 << 50),
            (folders.write(1, "said to be as large as can be", b"short"), u64::MAX),
            (folders.write(0, "binary grown", &binary), 10),
        ];
        let (listed, progress) = (Listed(listed.to_vec()), Progress::default());
        for leave_large in [false, true] {
            let got = Mutex::new([None; 9]);
            let totals = stream(&listed, Options { leave_large, ..Options::default() }, &AtomicBool::new(false), &progress, &|i, read| {
                got.lock().unwrap()[i] = Some(match read {
                    Read::Bytes { bytes, complete } => (bytes.len(), complete),
                    Read::Large => (0, false),
                    Read::Failed(code) => panic!("error {code}"),
                });
            });
            let left = if leave_large { (0, false) } else { (LARGE + 1, true) };
            let head = got.lock().unwrap()[2].unwrap().0;
            assert!(head < LARGE);
            let part = (100_000, true);
            assert_eq!(got.into_inner().unwrap(), [left, left, (head, false), (LARGE, true), (5, true), part, part, (5, true), (head, false)].map(Some));
            assert_eq!(totals, Totals { files: 9, failed: 0 });
        }
        assert_eq!(progress.files.into_inner(), 18);
    }

    #[test]
    fn stopping_ends_the_search_without_starting_further_files() {
        let folders = Folders::new("stop");
        let listed = Listed((0..2000).map(|i| (folders.write(i % 2, &format!("{i}.txt"), b"text"), 4)).collect());
        let (stop, progress) = (AtomicBool::new(false), Progress::default());
        let seen = AtomicUsize::new(0);
        let totals = stream(&listed, Options { threads: 4, ..Options::default() }, &stop, &progress, &|_, _| {
            if seen.fetch_add(1, Ordering::Relaxed) == 20 {
                stop.store(true, Ordering::Relaxed);
            }
        });
        // Each of the four threads may have been past the check once.
        assert!((21..=24).contains(&totals.files), "{totals:?}");
    }

    #[test]
    fn a_panic_in_a_visit_reaches_the_caller_soon() {
        let folders = Folders::new("panic");
        let path = folders.write(0, "a.txt", b"text");
        let listed = Listed(vec![(path, 4); 100_000]);
        let began = Instant::now();
        let ended = std::panic::catch_unwind(|| {
            stream(&listed, Options { threads: 4, ..Options::default() }, &AtomicBool::new(false), &Progress::default(), &|i, _| assert!(i != 10, "planted"));
        });
        assert!(ended.is_err());
        assert!(began.elapsed() < Duration::from_secs(5));
    }
}
