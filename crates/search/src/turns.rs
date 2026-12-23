//! A limit on how many large files are in memory at once, for searches that
//! read with more threads than there is memory for.
//!
//! The buffer one large file was read into serves the next: Windows clears
//! every page of new memory, which takes about as long as reading the file.
use crate::crew;
use std::{
    mem,
    sync::{Condvar, Mutex, MutexGuard, PoisonError},
};

/// Files larger than this take turns.
pub const LARGE: u64 = 16 << 20;

/// The turns of one search, shared by its threads.
pub struct Turns {
    most: usize,
    state: Mutex<State>,
    freed: Condvar,
}

#[derive(Default)]
struct State {
    held: usize,
    /// Buffers of large files that are done with. Together with those of the turns there are never more than `most`.
    spare: Vec<Vec<u8>>,
}

/// Held while a large file is in memory; the next one may be read once it is dropped.
pub struct Turn<'a> {
    turns: &'a Turns,
    /// The thread's own buffer, while it uses one that was lent to it.
    own: Vec<u8>,
}

impl Turns {
    /// For a search told to use `threads` threads, each of which may then hold
    /// a large file; 0 when nobody said, for as many as keep the processors busy.
    pub fn new(threads: usize) -> Self {
        let most = if threads == 0 { crew::working_threads() } else { threads };
        Self { most, state: Mutex::default(), freed: Condvar::new() }
    }

    pub fn wait(&self) -> Turn<'_> {
        let waiting = |state: &mut State| state.held >= self.most;
        self.freed.wait_while(self.state(), waiting).unwrap_or_else(PoisonError::into_inner).held += 1;
        Turn { turns: self, own: Vec::new() }
    }

    fn state(&self) -> MutexGuard<'_, State> {
        self.state.lock().unwrap_or_else(PoisonError::into_inner)
    }
}

impl Turn<'_> {
    /// Moves what `content` holds so far into the buffer of an earlier large file, when one is spare.
    pub(crate) fn lend(&mut self, content: &mut Vec<u8>) {
        let spare = self.turns.state().spare.pop();
        // A buffer that has grown large already takes the place of the spare one.
        if let Some(mut spare) = spare.filter(|_| content.capacity() as u64 <= LARGE) {
            spare.clear();
            spare.extend_from_slice(content);
            self.own = mem::replace(content, spare);
        }
    }

    /// Ends the turn and leaves the large buffer in `content` to the next one.
    pub(crate) fn give_back(mut self, content: &mut Vec<u8>) {
        let large = mem::replace(content, mem::take(&mut self.own));
        self.turns.state().spare.push(large);
    }
}

impl Drop for Turn<'_> {
    fn drop(&mut self) {
        self.turns.state().held -= 1;
        self.turns.freed.notify_one();
    }
}
