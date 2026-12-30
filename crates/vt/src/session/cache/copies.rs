//! Copies of a task that run at the same time in one `vp run`.
//!
//! When the scripts of many packages call `vp run -t build`, one run has the
//! same task many times. Copies that become ready together all miss the cache
//! and run together, writing the same files. When the first one succeeds,
//! another one may have just emptied a file, and nothing shows that it isn't
//! what the task wrote. So only the last copy that runs has its result stored.
//! Until then, copies that aren't running yet wait, and then hit its entry.

use std::sync::{Arc, Mutex, MutexGuard, PoisonError};

use rustc_hash::FxHashMap;
use tokio::sync::Notify;
use tokio_util::sync::CancellationToken;

/// The tasks that are running, or whose result is being stored, by encoded
/// cache key.
#[derive(Debug, Default)]
pub struct Copies {
    tasks: Mutex<FxHashMap<Vec<u8>, State>>,
    /// Notified when a copy ends.
    ended: Notify,
}

#[derive(Debug, Default)]
struct State {
    /// How many copies are running.
    running: usize,
    /// Whether a copy succeeded while others were running.
    succeeded: bool,
    /// Whether the last copy's result is being stored.
    storing: bool,
}

impl Copies {
    fn lock(&self) -> MutexGuard<'_, FxHashMap<Vec<u8>, State>> {
        self.tasks.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Whether there will soon be an entry to hit, unless the copies that are
    /// still running fail.
    fn is_settling(&self, cache_key: &[u8]) -> bool {
        self.lock().get(cache_key).is_some_and(|state| state.succeeded || state.storing)
    }
}

/// The copies of one task.
#[derive(Debug, Clone)]
pub struct TaskCopies {
    copies: Arc<Copies>,
    cache_key: Vec<u8>,
}

impl TaskCopies {
    pub const fn new(copies: Arc<Copies>, cache_key: Vec<u8>) -> Self {
        Self { copies, cache_key }
    }

    /// If another copy succeeded and its result isn't stored yet, waits until
    /// that's done or `cancel_token` is cancelled. Returns whether it waited, so
    /// an earlier lookup is outdated.
    pub async fn wait(&self, cancel_token: &CancellationToken) -> bool {
        let mut waited = false;
        loop {
            // Created before the check, so that no copy ends unnoticed.
            let ended = self.copies.ended.notified();
            if !self.copies.is_settling(&self.cache_key) {
                return waited;
            }
            waited = true;
            if cancel_token.run_until_cancelled(ended).await.is_none() {
                return true;
            }
        }
    }

    /// Registers a copy that starts running.
    pub fn start(self) -> RunningCopy {
        self.copies.lock().entry(self.cache_key.clone()).or_default().running += 1;
        RunningCopy(self)
    }
}

/// A copy that is running. It has failed when this is dropped.
#[derive(Debug)]
pub struct RunningCopy(TaskCopies);

impl RunningCopy {
    /// Ends a copy that succeeded. Returns a guard to hold while its result is
    /// stored, or `None` if other copies are still running, which leaves that
    /// to the last of them.
    pub fn succeed(self) -> Option<StoringCopy> {
        let mut tasks = self.0.copies.lock();
        let state = tasks.get_mut(&self.0.cache_key)?;
        if state.running > 1 {
            state.succeeded = true;
            return None;
        }
        state.storing = true;
        drop(tasks);
        Some(StoringCopy(self.0.clone()))
    }
}

impl Drop for RunningCopy {
    fn drop(&mut self) {
        let TaskCopies { copies, cache_key } = &self.0;
        let mut tasks = copies.lock();
        if let Some(state) = tasks.get_mut(cache_key) {
            state.running -= 1;
            if state.running == 0 {
                state.succeeded = false;
                if !state.storing {
                    tasks.remove(cache_key);
                }
            }
        }
        drop(tasks);
        copies.ended.notify_waiters();
    }
}

/// The last copy, while its result is stored.
#[derive(Debug)]
pub struct StoringCopy(TaskCopies);

impl Drop for StoringCopy {
    fn drop(&mut self) {
        let TaskCopies { copies, cache_key } = &self.0;
        // No copy starts while a result is stored.
        copies.lock().remove(cache_key);
        copies.ended.notify_waiters();
    }
}

#[cfg(test)]
mod tests {
    use futures_util::{FutureExt as _, poll};

    use super::*;

    fn task(copies: &Arc<Copies>, cache_key: &[u8]) -> TaskCopies {
        TaskCopies::new(Arc::clone(copies), cache_key.to_vec())
    }

    #[tokio::test]
    async fn only_the_last_copy_is_stored_and_later_copies_wait_for_it() {
        let copies = Arc::default();
        let token = CancellationToken::new();
        let a = || task(&copies, b"a");
        // Copies run together as long as none has succeeded.
        assert!(!a().wait(&token).await);
        let (first, second, third) = (a().start(), a().start(), a().start());
        assert!(!a().wait(&token).await);

        assert!(first.succeed().is_none());
        let later = a();
        let mut later = Box::pin(later.wait(&token));
        assert!(poll!(&mut later).is_pending());
        // Another task doesn't wait.
        assert_eq!(task(&copies, b"b").wait(&token).now_or_never(), Some(false));

        drop(second);
        assert!(poll!(&mut later).is_pending());
        let storing = third.succeed();
        assert!(storing.is_some());
        assert!(poll!(&mut later).is_pending());
        drop(storing);
        assert!(later.await);
        assert!(copies.lock().is_empty());
    }

    #[tokio::test]
    async fn waiting_ends_when_the_last_copy_fails_or_the_run_stops() {
        let copies = Arc::default();
        let token = CancellationToken::new();
        let a = || task(&copies, b"a");
        let (first, second) = (a().start(), a().start());
        assert!(first.succeed().is_none());
        let (later, cancelled) = (a(), a());
        let mut later = Box::pin(later.wait(&token));
        assert!(poll!(&mut later).is_pending());
        let stop = CancellationToken::new();
        let mut cancelled = Box::pin(cancelled.wait(&stop));
        assert!(poll!(&mut cancelled).is_pending());
        stop.cancel();
        assert!(cancelled.await);

        drop(second);
        assert!(later.await);
        assert!(copies.lock().is_empty());
        // The next copy starts over.
        assert!(a().start().succeed().is_some());
    }
}
