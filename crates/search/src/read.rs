//! Reading what is in one file, and telling whether it is text.
use crate::{
    account::{self, Step},
    crew,
};
use std::{
    borrow::Cow,
    sync::{
        atomic::{AtomicBool, AtomicU64, Ordering},
        Condvar, Mutex, PoisonError,
    },
};
use windows_sys::Win32::{
    Foundation::{CloseHandle, GetLastError, ERROR_NOT_ENOUGH_MEMORY, GENERIC_READ, HANDLE, INVALID_HANDLE_VALUE},
    Storage::FileSystem::{CreateFileW, ReadFile, FILE_SHARE_DELETE, FILE_SHARE_READ, FILE_SHARE_WRITE, OPEN_EXISTING},
};

/// What is read of a large file before deciding whether it is text.
const HEAD: usize = 64 * 1024;
/// The most asked for in one read, so that a search is stopped within a few milliseconds.
const BLOCK: usize = 4 << 20;
/// Files larger than this take turns: only so many of them are in memory at once.
pub(crate) const LARGE: u64 = 16 << 20;

/// Whether bytes start with a UTF-16 byte-order mark (and not a UTF-32 one).
fn utf16_mark(bytes: &[u8]) -> bool {
    matches!(bytes, [0xFF, 0xFE, ..] | [0xFE, 0xFF, ..]) && !bytes.starts_with(&[0xFF, 0xFE, 0, 0])
}

/// A file that starts with a UTF-16 byte-order mark, as UTF-8 text without
/// the mark; None for any other file. Unpaired halves become U+FFFD.
fn utf16(bytes: &[u8]) -> Option<String> {
    if !utf16_mark(bytes) {
        return None;
    }
    let little = bytes[0] == 0xFF;
    let units = bytes[2..].chunks_exact(2).map(|pair| if little { u16::from_le_bytes([pair[0], pair[1]]) } else { u16::from_be_bytes([pair[0], pair[1]]) });
    Some(char::decode_utf16(units).map(|c| c.unwrap_or(char::REPLACEMENT_CHARACTER)).collect())
}

/// The text to search in a file's bytes, or None when they are not text: a
/// file with a zero byte, or one of which only the head was read because that
/// held one. UTF-16 text comes as UTF-8, so positions in it are positions in that.
pub fn text(bytes: &[u8], complete: bool) -> Option<Cow<'_, [u8]>> {
    let content = utf16(bytes).map_or(Cow::Borrowed(bytes), |text| Cow::Owned(text.into_bytes()));
    (complete && memchr::memchr(0, &content).is_none()).then_some(content)
}

/// How far a file was read.
pub(crate) enum Reached<'a> {
    /// To its end. A large file holds its turn until this is dropped.
    End { _turn: Turn<'a> },
    /// The head held a zero byte, so the rest was left.
    Head,
    /// It is large, and the reader leaves large files to its caller.
    Large,
    /// The search was stopped.
    Stopped,
}
/// Room for `more` bytes, or Windows' error code when there is not enough memory.
fn reserve(into: &mut Vec<u8>, more: usize) -> Result<(), u32> {
    into.try_reserve(more).map_err(|_| ERROR_NOT_ENOUGH_MEMORY)
}

/// An open file, closed when dropped.
struct Open(HANDLE);

impl Open {
    fn file(path: &[u16]) -> Result<Self, u32> {
        let opening = account::begin();
        let handle = unsafe {
            CreateFileW(
                path.as_ptr(), GENERIC_READ, FILE_SHARE_READ | FILE_SHARE_WRITE | FILE_SHARE_DELETE, std::ptr::null(), OPEN_EXISTING, 0,
                std::ptr::null_mut(),
            )
        };
        let failure = if handle == INVALID_HANDLE_VALUE { Err(unsafe { GetLastError() }) } else { Ok(Self(handle)) };
        account::end(Step::FileOpen, opening);
        failure
    }

    /// Appends up to `want` bytes and returns how many there were.
    fn read(&self, into: &mut Vec<u8>, want: usize) -> Result<usize, u32> {
        reserve(into, want)?;
        let mut got = 0u32;
        let reading = account::begin();
        let read = unsafe { ReadFile(self.0, into.spare_capacity_mut().as_mut_ptr().cast(), want as u32, &mut got, std::ptr::null_mut()) };
        let failure = if read == 0 { Err(unsafe { GetLastError() }) } else { Ok(got as usize) };
        account::end(Step::FileRead, reading);
        unsafe { into.set_len(into.len() + got as usize) };
        failure
    }
}

impl Drop for Open {
    fn drop(&mut self) {
        // Closing here measured faster than handing handles to a closing thread,
        // which became the bottleneck (twice as slow over 29,498 files).
        let closing = account::begin();
        unsafe { CloseHandle(self.0) };
        account::end(Step::FileClose, closing);
    }
}

/// How the files of one search are read, shared by its threads.
pub(crate) struct Reader<'a> {
    /// Read a file to its end even when its head holds a zero byte.
    pub whole: bool,
    /// The sizes come from a listing made just now, so a file of the listed size has been read whole.
    pub sizes_fresh: bool,
    /// Read only the head of a large file and leave the rest to the caller.
    pub leave_large: bool,
    /// Set to end the search: checked between the blocks of a file.
    pub stop: &'a AtomicBool,
    /// Counts the bytes as they are read.
    pub bytes: &'a AtomicU64,
    pub turns: Turns,
}

impl Reader<'_> {
    /// Reads a file into `into`. `path` ends with a zero; `size` is what a
    /// listing said and may be out of date. Fails with Windows' error code.
    pub(crate) fn file(&self, path: &[u16], size: u64, into: &mut Vec<u8>) -> Result<Reached<'_>, u32> {
        into.clear();
        let open = Open::file(path)?;
        // The listing gave the size; one read usually takes the whole file, and a
        // second, empty one confirms the end only if the file has grown since.
        // Ask for exactly what the listing says is there, never for the whole
        // spare capacity: Windows checks every page of the buffer it is offered,
        // so offering megabytes for a small file costs time for nothing.
        // A large file is read in steps, its head and then exactly the rest, so a
        // binary one (a zero byte in its head) is left after the head; a search
        // skips any file with a zero byte, and the rest cannot change that.
        let listed = size as usize;
        // With sizes that may be old, one byte more is asked for: getting it shows that the file has grown.
        let expected = (listed + usize::from(!self.sizes_fresh)).max(1);
        let mut turn = Turn(None);
        let mut head = listed > HEAD;
        let mut want = if head { HEAD } else { expected };
        loop {
            let got = open.read(into, want)?;
            self.bytes.fetch_add(got as u64, Ordering::Relaxed);
            if head {
                head = false;
                // UTF-16 text has zero bytes too; a file with its mark is read on and decoded.
                if !self.whole && memchr::memchr(0, into).is_some() && !utf16_mark(into) {
                    return Ok(Reached::Head);
                }
                if size > LARGE {
                    if self.leave_large && got == HEAD {
                        return Ok(Reached::Large);
                    }
                    turn = self.turns.wait();
                }
                if got == HEAD {
                    reserve(into, expected - HEAD)?;
                }
            }
            // Anything but the listed size (a file that shrank or grew) is followed to its end.
            if got == 0 || (into.len() == listed && (self.sizes_fresh || got < want)) {
                return Ok(Reached::End { _turn: turn });
            }
            if self.stop.load(Ordering::Relaxed) {
                return Ok(Reached::Stopped);
            }
            // With sizes that may be old, a file can turn out to be large only now.
            if self.leave_large && !self.sizes_fresh && into.len() as u64 > LARGE {
                return Ok(Reached::Large);
            }
            want = if got == want && into.len() < expected { (expected - into.len()).min(BLOCK) } else { into.len().clamp(HEAD, BLOCK) };
        }
    }
}

/// Gives the memory of a large file back, before its turn ends.
pub(crate) fn release(content: &mut Vec<u8>) {
    if content.capacity() as u64 > LARGE {
        *content = Vec::new();
    }
}
/// Lets only so many large files be in memory at once, whatever the number of threads.
#[derive(Default)]
pub(crate) struct Turns {
    held: Mutex<usize>,
    freed: Condvar,
}

/// Held while a large file is in memory; the next one may be read once it is dropped.
pub(crate) struct Turn<'a>(Option<&'a Turns>);

impl Turns {
    fn wait(&self) -> Turn<'_> {
        let held = self.held.lock().unwrap_or_else(PoisonError::into_inner);
        let mut held = self.freed.wait_while(held, |held| *held >= crew::working_threads()).unwrap_or_else(PoisonError::into_inner);
        *held += 1;
        Turn(Some(self))
    }
}
impl Drop for Turn<'_> {
    fn drop(&mut self) {
        if let Some(turns) = self.0 {
            *turns.held.lock().unwrap_or_else(PoisonError::into_inner) -= 1;
            turns.freed.notify_one();
        }
    }
}
