//! Copies of a task that run at the same time in one `vp run`.
//!
//! When the scripts of many packages call `vp run -t build`, one run has the
//! same task many times. Copies that become ready together all miss the cache
//! and run together, writing the same files. When the first one succeeds,
//! another one may have just emptied a file, and nothing shows that it isn't
//! what the task wrote. So only the last copy that runs has its result stored.
//! Until then, copies that aren't running yet wait, and then hit its entry.
//!
//! Copies that hit restore the same files. A lookup that checks these files
//! meanwhile could find one missing, so it doesn't run at the same time as a
//! restore of the same task. Other tasks don't wait for each other here.

use std::sync::{
    Arc, Mutex, MutexGuard, PoisonError,
    atomic::{AtomicU64, Ordering},
};

use rustc_hash::FxHashMap;
use tokio::sync::{Notify, OwnedRwLockReadGuard, OwnedRwLockWriteGuard, RwLock};
use tokio_util::sync::CancellationToken;

/// The tasks that are running, or whose result is being stored, by encoded
/// cache key.
#[derive(Debug, Default)]
pub struct Copies {
    tasks: Mutex<FxHashMap<Vec<u8>, State>>,
    /// Notified when a copy ends.
    ended: Notify,
    /// What the copies of each task share for the whole run, by encoded cache
    /// key.
    shared: Mutex<FxHashMap<Vec<u8>, Arc<Shared>>>,
}

#[derive(Debug, Default)]
struct Shared {
    /// Held for reading by lookups, and for writing by restores.
    restore: Arc<RwLock<()>>,
    /// How often the run recorded an entry of the task.
    recorded: AtomicU64,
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

    fn shared(&self, cache_key: &[u8]) -> Arc<Shared> {
        let mut shared = self.shared.lock().unwrap_or_else(PoisonError::into_inner);
        if let Some(shared) = shared.get(cache_key) {
            return Arc::clone(shared);
        }
        Arc::clone(shared.entry(cache_key.to_vec()).or_default())
    }

    /// Call this once an entry of the task was recorded, which replaces the
    /// previous one and deletes its archive.
    pub fn add_recorded(&self, cache_key: &[u8]) {
        self.shared(cache_key).recorded.fetch_add(1, Ordering::SeqCst);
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
    shared: Arc<Shared>,
}

impl TaskCopies {
    pub fn new(copies: Arc<Copies>, cache_key: Vec<u8>) -> Self {
        let shared = copies.shared(&cache_key);
        Self { copies, cache_key, shared }
    }

    /// How often this run recorded an entry of the task. If this changes after a
    /// lookup started, the lookup is outdated.
    pub fn recorded(&self) -> u64 {
        self.shared.recorded.load(Ordering::SeqCst)
    }

    /// Waits until no copy restores its outputs. None does as long as the guard
    /// is held. Returns `None` if `cancel_token` is cancelled first.
    pub async fn start_lookup(
        &self,
        cancel_token: &CancellationToken,
    ) -> Option<OwnedRwLockReadGuard<()>> {
        cancel_token.run_until_cancelled(Arc::clone(&self.shared.restore).read_owned()).await
    }

    /// Waits until no copy looks for its entry or restores its outputs. None
    /// does as long as the guard is held. Returns `None` if `cancel_token` is
    /// cancelled first.
    pub async fn start_restore(
        &self,
        cancel_token: &CancellationToken,
    ) -> Option<OwnedRwLockWriteGuard<()>> {
        cancel_token.run_until_cancelled(Arc::clone(&self.shared.restore).write_owned()).await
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
        let TaskCopies { copies, cache_key, .. } = &self.0;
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
        let TaskCopies { copies, cache_key, .. } = &self.0;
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
    async fn only_copies_of_a_task_wait_for_its_restore() {
        let copies = Arc::default();
        let token = CancellationToken::new();
        let (a, other_a, b) = (task(&copies, b"a"), task(&copies, b"a"), task(&copies, b"b"));

        other_a.copies.add_recorded(b"a");
        assert_eq!((a.recorded(), b.recorded()), (1, 0));

        // Copies can look at the same time.
        let lookups = (a.start_lookup(&token).await, other_a.start_lookup(&token).await);
        let mut restore = Box::pin(a.start_restore(&token));
        assert!(poll!(&mut restore).is_pending());
        drop(lookups);
        let restoring = restore.await;
        assert!(restoring.is_some());

        let mut lookup = Box::pin(other_a.start_lookup(&token));
        assert!(poll!(&mut lookup).is_pending());
        assert!(b.start_lookup(&token).now_or_never().is_some());
        assert!(b.start_restore(&token).now_or_never().is_some());
        drop(restoring);
        assert!(lookup.await.is_some());

        let _restoring = a.start_restore(&token).await;
        token.cancel();
        assert!(other_a.start_lookup(&token).await.is_none());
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
