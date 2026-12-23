//! A limit on how many large files are in memory at once, for searches that
//! read with more threads than there is memory for.
use crate::crew;
use std::sync::{Condvar, Mutex, PoisonError};

/// Files larger than this take turns.
pub const LARGE: u64 = 16 << 20;

/// The turns of one search, shared by its threads.
pub struct Turns {
    most: usize,
    held: Mutex<usize>,
    freed: Condvar,
}

/// Held while a large file is in memory; the next one may be read once it is dropped.
pub struct Turn<'a>(&'a Turns);

impl Turns {
    /// For a search told to use `threads` threads, each of which may then hold
    /// a large file; 0 when nobody said, for as many as keep the processors busy.
    pub fn new(threads: usize) -> Self {
        let most = if threads == 0 { crew::working_threads() } else { threads };
        Self { most, held: Mutex::new(0), freed: Condvar::new() }
    }

    pub fn wait(&self) -> Turn<'_> {
        let held = self.held.lock().unwrap_or_else(PoisonError::into_inner);
        let mut held = self.freed.wait_while(held, |held| *held >= self.most).unwrap_or_else(PoisonError::into_inner);
        *held += 1;
        Turn(self)
    }
}

impl Drop for Turn<'_> {
    fn drop(&mut self) {
        *self.0.held.lock().unwrap_or_else(PoisonError::into_inner) -= 1;
        self.0.freed.notify_one();
    }
}
