//! The threads that share out a search.
//!
//! Enough threads to keep the processors busy start at once. A search that
//! reads files wants more than that, because a thread that waits for the drive
//! uses no processor; those are started one at a time, each by the one before
//! it once that has found work, so a small folder is searched before many of
//! them exist and does not pay for starting them.
use crate::account;
use std::{
    any::Any,
    panic::AssertUnwindSafe,
    sync::{
        atomic::{AtomicBool, AtomicUsize, Ordering},
        Mutex, PoisonError,
    },
    thread::{Builder, Scope},
};

/// Threads that keep the processors busy. Listing folders and searching text
/// already in memory is no faster with more than 12.
pub fn working_threads() -> usize {
    let logical = std::thread::available_parallelism().map_or(4, |n| n.get());
    (logical * 3 / 4).clamp(1, 12)
}

/// Reads kept going for each thread the processors can use.
const READS_PER_THREAD: usize = 4;

/// Threads for searching what is in files. Most of them wait when the files
/// are not in memory yet.
pub fn reading_threads() -> usize {
    working_threads() * READS_PER_THREAD
}

/// One thread's place in the crew.
pub struct Member<'a> {
    /// Starts the next thread; only the newest one has it, until it finds work.
    follow: Option<&'a dyn Fn()>,
    /// Set when a thread of the crew has panicked.
    broken: &'a AtomicBool,
}

impl Member<'_> {
    /// Call when a piece of work was found.
    pub fn found_work(&mut self) {
        if let Some(follow) = self.follow.take() {
            follow();
        }
    }

    /// Whether another thread has panicked, so that the work is lost anyway.
    pub fn abandoned(&self) -> bool {
        self.broken.load(Ordering::Relaxed)
    }
}

/// The threads at work, and what they leave behind.
struct Crew<W, S> {
    threads: usize,
    work: W,
    /// Threads started so far, or refused because there were enough.
    started: AtomicUsize,
    broken: AtomicBool,
    given: Mutex<Vec<S>>,
    panicked: Mutex<Option<Box<dyn Any + Send>>>,
}

impl<W: Fn(&mut Member) -> S + Sync, S: Send> Crew<W, S> {
    /// One thread's whole life. One with a `follower` starts the next when it finds work.
    fn serve<'scope>(&'scope self, scope: &'scope Scope<'scope, '_>, follower: bool) {
        let follow = || self.add(scope);
        let mut member = Member { follow: if follower { Some(&follow) } else { None }, broken: &self.broken };
        account::thread_begins();
        // Nothing of an ended thread is used after a panic, which goes on to the caller.
        let ended = std::panic::catch_unwind(AssertUnwindSafe(|| (self.work)(&mut member)));
        account::thread_ends();
        match ended {
            Ok(state) => self.given.lock().unwrap_or_else(PoisonError::into_inner).push(state),
            Err(panic) => {
                self.broken.store(true, Ordering::Relaxed);
                *self.panicked.lock().unwrap_or_else(PoisonError::into_inner) = Some(panic);
            }
        }
    }

    fn add<'scope>(&'scope self, scope: &'scope Scope<'scope, '_>) {
        if self.started.fetch_add(1, Ordering::Relaxed) < self.threads {
            // When Windows has no room for another thread, the ones there are do the work.
            let _ = Builder::new().spawn_scoped(scope, move || self.serve(scope, true));
        }
    }
}

/// Runs `work` on up to `threads` threads and returns what each gave. `work`
/// goes from piece to piece, calling `found_work` for each, and returns when
/// nothing is left. A panic in a thread goes on to the caller once all have ended.
pub fn run<S: Send>(threads: usize, work: impl Fn(&mut Member) -> S + Sync) -> Vec<S> {
    let threads = threads.max(1);
    let at_once = threads.min(working_threads());
    let crew = Crew { threads, work, started: AtomicUsize::new(at_once), broken: AtomicBool::new(false), given: Mutex::default(), panicked: Mutex::default() };
    let shared = &crew;
    std::thread::scope(|scope| {
        for _ in 0..at_once {
            scope.spawn(move || shared.serve(scope, false));
        }
        shared.add(scope);
    });
    if let Some(panic) = crew.panicked.into_inner().unwrap_or_else(PoisonError::into_inner) {
        std::panic::resume_unwind(panic);
    }
    crew.given.into_inner().unwrap_or_else(PoisonError::into_inner)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::{sync::Condvar, time::Duration};

    #[test]
    fn threads_that_wait_are_joined_by_more_until_all_asked_for_are_at_work() {
        // Every piece waits until all are taken, so this ends only when each has a thread of its own.
        let pieces = working_threads() + 5;
        let (next, taken, all) = (AtomicUsize::new(0), Mutex::new(0), Condvar::new());
        let done = run(pieces, |member| {
            let mut done = 0;
            while next.fetch_add(1, Ordering::Relaxed) < pieces {
                member.found_work();
                let mut count = taken.lock().unwrap();
                *count += 1;
                all.notify_all();
                let (_count, late) = all.wait_timeout_while(count, Duration::from_secs(20), |count| *count < pieces).unwrap();
                assert!(!late.timed_out(), "a piece had no thread");
                done += 1;
            }
            done
        });
        assert_eq!(done.iter().sum::<usize>(), pieces);
        assert_eq!(done.len(), pieces);
    }

    #[test]
    fn no_more_threads_start_than_asked_for() {
        for threads in [1, 2, working_threads() + 1] {
            let next = AtomicUsize::new(0);
            let done = run(threads, |member| {
                while next.fetch_add(1, Ordering::Relaxed) < 10_000 {
                    member.found_work();
                }
            });
            assert!(done.len() <= threads);
        }
    }
}
