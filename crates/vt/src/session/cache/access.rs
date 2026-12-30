//! Keeps work on task outputs that runs off the scheduler's thread apart.
//!
//! Tasks that run together can have the same outputs. A restore replaces files,
//! so anything else that runs meanwhile could find them missing or half
//! written: another restore would fail or leave a mix of both tasks' files, and
//! an update would archive them like that. A lookup would find its inputs
//! changed, since a task's inputs can be outputs, its own among them.
//!
//! A run can also have the same task several times, such as when the scripts of
//! many packages call `vp run -t build`. While one copy's entry is being
//! stored, the others wait for it, both before they look it up and before they
//! run. Otherwise they would run the task again while its outputs are archived.

use std::{
    num::NonZeroUsize,
    sync::{Arc, Mutex, PoisonError, Weak},
    thread::available_parallelism,
};

use rustc_hash::FxHashMap;
use tokio::sync::{
    OwnedRwLockReadGuard, OwnedRwLockWriteGuard, OwnedSemaphorePermit, RwLock, Semaphore,
};
use tokio_util::sync::CancellationToken;

/// Every wait here ends in the order it began, so none waits forever.
#[derive(Debug)]
pub struct OutputAccess {
    /// Read by lookups and updates, written by restores.
    files: Arc<RwLock<()>>,
    /// How many updates can still start. They keep a CPU busy, and each one
    /// takes memory to compress an archive.
    updates: Arc<Semaphore>,
    /// Read by restores from the time they wait, written to replace an entry,
    /// which removes the archive of the old one.
    archives: Arc<RwLock<()>>,
    /// By encoded cache key, written by an update until its entry is stored.
    entries: Mutex<FxHashMap<Vec<u8>, Weak<RwLock<()>>>>,
}

impl Default for OutputAccess {
    fn default() -> Self {
        let updates = available_parallelism().map_or(1, NonZeroUsize::get);
        Self {
            files: Arc::default(),
            updates: Arc::new(Semaphore::new(updates)),
            archives: Arc::default(),
            entries: Mutex::default(),
        }
    }
}

/// Lets an update read the files of a task that just ran. No restore runs until
/// it's dropped.
#[derive(Debug)]
pub struct UpdateAccess {
    _files: OwnedRwLockReadGuard<()>,
    _update: OwnedSemaphorePermit,
}

/// Lets a restore write files. No other restore, no lookup and no update runs
/// until it's dropped, and no archive is removed.
#[derive(Debug)]
pub struct RestoreAccess {
    _files: OwnedRwLockWriteGuard<()>,
    _archives: OwnedRwLockReadGuard<()>,
}

impl OutputAccess {
    /// Starts an update of the entry under `cache_key`, once no other update of
    /// it is running. It ends when the guard is dropped.
    pub async fn update_entry(&self, cache_key: Vec<u8>) -> OwnedRwLockWriteGuard<()> {
        let entry = {
            let mut entries = self.entries.lock().unwrap_or_else(PoisonError::into_inner);
            let running = entries.entry(cache_key).or_default();
            running.upgrade().unwrap_or_else(|| {
                let entry = Arc::default();
                *running = Arc::downgrade(&entry);
                entry
            })
        };
        entry.write_owned().await
    }

    /// Waits for the updates of the entry under `cache_key` that have started.
    pub async fn wait_for_entry(&self, cache_key: &[u8]) {
        let running = self
            .entries
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .get(cache_key)
            .and_then(Weak::upgrade);
        if let Some(entry) = running {
            drop(entry.read().await);
        }
    }

    /// Waits until a lookup can read files. No restore runs until the guard is
    /// dropped. Returns `None` if `stop_token` is cancelled first.
    pub async fn lookup(&self, stop_token: &CancellationToken) -> Option<OwnedRwLockReadGuard<()>> {
        stop_token.run_until_cancelled(Arc::clone(&self.files).read_owned()).await
    }

    /// Waits until an update can run. Returns `None` if `stop_token` is
    /// cancelled first.
    pub async fn update(&self, stop_token: &CancellationToken) -> Option<UpdateAccess> {
        stop_token
            .run_until_cancelled(async {
                let update = Arc::clone(&self.updates).acquire_owned().await.ok()?;
                let files = Arc::clone(&self.files).read_owned().await;
                Some(UpdateAccess { _files: files, _update: update })
            })
            .await
            .flatten()
            .filter(|_| !stop_token.is_cancelled())
    }

    /// Waits until a restore can run. Returns `None` if `stop_token` is
    /// cancelled first.
    pub async fn restore(&self, stop_token: &CancellationToken) -> Option<RestoreAccess> {
        stop_token
            .run_until_cancelled(async {
                let archives = Arc::clone(&self.archives).read_owned().await;
                let files = Arc::clone(&self.files).write_owned().await;
                RestoreAccess { _files: files, _archives: archives }
            })
            .await
            // Both can be ready at once.
            .filter(|_| !stop_token.is_cancelled())
    }

    /// Waits for the restores that already have a hit, since they still need
    /// its archive. An archive can be removed until the guard is dropped.
    pub async fn remove_archives(&self) -> OwnedRwLockWriteGuard<()> {
        Arc::clone(&self.archives).write_owned().await
    }
}

#[cfg(test)]
mod tests {
    use futures_util::{FutureExt as _, poll};

    use super::*;

    #[tokio::test]
    async fn updates_run_together_up_to_the_limit() {
        let access = OutputAccess::default();
        let stop = CancellationToken::new();
        let limit = access.updates.available_permits();
        let first = access.update(&stop).await.unwrap();
        let others: Vec<_> =
            futures_util::future::join_all((1..limit).map(|_| access.update(&stop))).await;
        assert!(others.iter().all(Option::is_some));
        let mut next = Box::pin(access.update(&stop));
        assert!(poll!(&mut next).is_pending());
        drop(first);
        assert!(next.await.is_some());
        drop(others);
    }

    #[tokio::test]
    async fn restores_run_alone_and_in_order() {
        let access = OutputAccess::default();
        let stop = CancellationToken::new();
        let update = access.update(&stop).await;
        let mut first = Box::pin(access.restore(&stop));
        let mut second = Box::pin(access.restore(&stop));
        assert!(poll!(&mut first).is_pending());
        assert!(poll!(&mut second).is_pending());
        // It asked last, so it doesn't get ahead of the restores.
        let mut later_update = Box::pin(access.update(&stop));
        assert!(poll!(&mut later_update).is_pending());
        let mut later_lookup = Box::pin(access.lookup(&stop));
        assert!(poll!(&mut later_lookup).is_pending());

        drop(update);
        assert!(poll!(&mut second).is_pending());
        let first = first.await;
        assert!(first.is_some());
        assert!(poll!(&mut second).is_pending());
        assert!(poll!(&mut later_update).is_pending());
        drop(first);
        let second = second.await;
        assert!(second.is_some());
        assert!(poll!(&mut later_update).is_pending());
        assert!(poll!(&mut later_lookup).is_pending());
        drop(second);
        assert!(later_update.await.is_some());
        assert!(later_lookup.await.is_some());
    }

    #[tokio::test]
    async fn archives_stay_until_waiting_restores_are_done() {
        let access = OutputAccess::default();
        let stop = CancellationToken::new();
        let update = access.update(&stop).await;
        let mut restore = Box::pin(access.restore(&stop));
        assert!(poll!(&mut restore).is_pending());
        let mut removal = Box::pin(access.remove_archives());
        assert!(poll!(&mut removal).is_pending());

        drop(update);
        let restore = restore.await;
        assert!(poll!(&mut removal).is_pending());
        drop(restore);
        removal.await;
    }

    #[tokio::test]
    async fn lookups_wait_for_updates_of_their_entry() {
        let access = OutputAccess::default();
        assert!(access.wait_for_entry(b"a").now_or_never().is_some());
        let first = access.update_entry(b"a".to_vec()).await;
        let mut second = Box::pin(access.update_entry(b"a".to_vec()));
        let mut lookup = Box::pin(access.wait_for_entry(b"a"));
        assert!(poll!(&mut second).is_pending());
        assert!(poll!(&mut lookup).is_pending());
        assert!(access.wait_for_entry(b"b").now_or_never().is_some());

        drop(first);
        let second = second.await;
        assert!(poll!(&mut lookup).is_pending());
        drop(second);
        lookup.await;
        assert!(access.wait_for_entry(b"a").now_or_never().is_some());
    }

    #[tokio::test]
    async fn stopping_ends_the_wait_and_leaves_nothing_held() {
        let access = OutputAccess::default();
        let (stop, other) = (CancellationToken::new(), CancellationToken::new());
        let running = access.restore(&other).await;
        let mut update = Box::pin(access.update(&stop));
        let mut restore = Box::pin(access.restore(&stop));
        assert!(poll!(&mut update).is_pending());
        assert!(poll!(&mut restore).is_pending());
        stop.cancel();
        assert!(access.lookup(&stop).await.is_none());
        assert!(update.await.is_none());
        assert!(restore.await.is_none());

        drop(running);
        assert!(access.update(&stop).await.is_none());
        assert!(access.restore(&stop).await.is_none());
        assert!(access.restore(&other).now_or_never().flatten().is_some());
        assert!(access.remove_archives().now_or_never().is_some());
    }
}
