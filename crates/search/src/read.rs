//! Reading what is in one file, and telling whether it is text.
use crate::{
    account::{self, Step},
    turns::{Turn, Turns, LARGE},
};
use std::{
    borrow::Cow,
    sync::atomic::{AtomicBool, AtomicU64, Ordering},
};
use windows_sys::Win32::{
    Foundation::{CloseHandle, GetLastError, ERROR_NOT_ENOUGH_MEMORY, GENERIC_READ, HANDLE, INVALID_HANDLE_VALUE},
    Storage::FileSystem::{CreateFileW, GetFileSizeEx, ReadFile, FILE_SHARE_DELETE, FILE_SHARE_READ, FILE_SHARE_WRITE, OPEN_EXISTING},
};

/// What is read of a large file before deciding whether it is text.
const HEAD: usize = 64 * 1024;
/// The most asked for in one read, so that a search is stopped within a few milliseconds.
const BLOCK: usize = 4 << 20;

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
    End { turn: Option<Turn<'a>> },
    /// The head held a zero byte, so the rest was left.
    Head,
    /// It is large, of this size by now, and the reader leaves large files to its caller.
    Large(u64),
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

    fn size(&self) -> Result<u64, u32> {
        let mut size = 0i64;
        let known = unsafe { GetFileSizeEx(self.0, &mut size) };
        if known == 0 { Err(unsafe { GetLastError() }) } else { Ok(size as u64) }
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
    /// Read only the head of a text file over this size and leave the rest to the caller. Not less than `LARGE`.
    pub leave_over: u64,
    /// Set to end the search: checked between the blocks of a file.
    pub stop: &'a AtomicBool,
    /// Counts the bytes as they are read.
    pub bytes: &'a AtomicU64,
    pub turns: Turns,
}

impl Reader<'_> {
    /// Whether a file is left after this head of it, as one with a zero byte is.
    /// UTF-16 text has zero bytes too; a file with its mark is read on and decoded.
    fn leaves(&self, head: &[u8]) -> bool {
        !self.whole && memchr::memchr(0, head).is_some() && !utf16_mark(head)
    }

    /// Waits until a large file, whose start is in `into`, may be read on.
    fn large_turn(&self, into: &mut Vec<u8>) -> Turn<'_> {
        let mut turn = self.turns.wait();
        turn.lend(into);
        turn
    }

    /// Reads a file into `into`. `path` ends with a zero; `listed` is the size a
    /// listing gave and may be out of date. Fails with Windows' error code.
    pub(crate) fn file(&self, path: &[u16], listed: u64, into: &mut Vec<u8>) -> Result<Reached<'_>, u32> {
        into.clear();
        let open = Open::file(path)?;
        // Room is made for the whole file, so an old size that is large is not relied on.
        let size = if self.sizes_fresh || listed <= LARGE { listed } else { open.size()? };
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
        let mut turn = None;
        let mut head = listed > HEAD;
        let mut want = if head { HEAD } else { expected };
        loop {
            let got = open.read(into, want)?;
            self.bytes.fetch_add(got as u64, Ordering::Relaxed);
            if head {
                head = false;
                if self.leaves(into) {
                    return Ok(Reached::Head);
                }
                if size > LARGE {
                    if size > self.leave_over && got == HEAD {
                        return Ok(Reached::Large(open.size()?));
                    }
                    turn = Some(self.large_turn(into));
                }
                if got == HEAD {
                    reserve(into, expected - HEAD)?;
                }
            }
            // Anything but the listed size (a file that shrank or grew) is followed to its end.
            if got == 0 || (into.len() == listed && (self.sizes_fresh || got < want)) {
                return Ok(Reached::End { turn });
            }
            if self.stop.load(Ordering::Relaxed) {
                return Ok(Reached::Stopped);
            }
            // A file listed as small can turn out to be large only now.
            if turn.is_none() && into.len() as u64 > LARGE {
                if !self.sizes_fresh && self.leaves(&into[..HEAD]) {
                    into.truncate(HEAD);
                    return Ok(Reached::Head);
                }
                if !self.sizes_fresh && into.len() as u64 > self.leave_over {
                    return Ok(Reached::Large(open.size()?));
                }
                turn = Some(self.large_turn(into));
            }
            want = if got == want && into.len() < expected { (expected - into.len()).min(BLOCK) } else { into.len().clamp(HEAD, BLOCK) };
        }
    }
}

/// Call when a file that was read into `content` is done with: the memory of a
/// large one goes to the next large file.
pub(crate) fn release(reached: Result<Reached, u32>, content: &mut Vec<u8>) {
    if let Ok(Reached::End { turn: Some(turn) }) = reached {
        turn.give_back(content);
    } else if content.capacity() as u64 > LARGE {
        // Reading it failed or was stopped.
        *content = Vec::new();
    }
}
