//! A task's turn to run, which it can give up until other tasks may have
//! restored files that its cached result needs.
//!
//! On a clean checkout with the cache kept, tasks that run at the same time are
//! looked up at the same time. If a linter lists a package folder that a build
//! makes `dist` in, its cached result can be from when `dist` was there. It
//! misses if it's looked up before the build's cached outputs are restored,
//! although it would hit a moment later. Running it doesn't help the next clean
//! checkout: by the time it lists the folder, `dist` is back.

use std::{
    cell::{Cell, RefCell},
    collections::BTreeSet,
    sync::Arc,
};

use tokio::sync::{Notify, OwnedMutexGuard, OwnedSemaphorePermit, Semaphore};

/// The tasks of a run that are being looked up in the cache or whose outputs are
/// being restored. A run schedules its tasks on one thread, so they share this
/// without locks.
#[derive(Default)]
pub struct Lookups {
    started: Cell<u64>,
    /// The numbers, counted by `started`, of those that haven't finished.
    unfinished: RefCell<BTreeSet<u64>>,
    finished: Notify,
}

impl Lookups {
    /// Wait until the lookups that have started by now, and the restores that
    /// follow them, have finished.
    async fn wait_for_started(&self) {
        let last = self.started.get();
        while self.unfinished.borrow().first().is_some_and(|first| *first <= last) {
            // No other task runs between the check and the wait, so none can
            // finish unnoticed in between.
            self.finished.notified().await;
        }
    }
}

/// A lookup, and the restore that follows it, of a task. They have finished once
/// this is dropped.
pub struct Lookup<'a> {
    lookups: &'a Lookups,
    number: u64,
}

impl Drop for Lookup<'_> {
    fn drop(&mut self) {
        self.lookups.unfinished.borrow_mut().remove(&self.number);
        self.lookups.finished.notify_waiters();
    }
}

/// A task's turn: a permit of its graph's semaphore.
pub struct Turn<'a> {
    semaphore: Arc<Semaphore>,
    /// `None` while the task has given up its turn, or once the graph has
    /// stopped.
    permit: Cell<Option<OwnedSemaphorePermit>>,
    lookups: &'a Lookups,
    /// Holds up the other copies of the task (see [`ExecutionCache::lock_task`]).
    ///
    /// [`ExecutionCache::lock_task`]: crate::session::cache::ExecutionCache::lock_task
    copy_guard: Cell<Option<OwnedMutexGuard<()>>>,
}

impl<'a> Turn<'a> {
    pub const fn new(
        semaphore: Arc<Semaphore>,
        permit: OwnedSemaphorePermit,
        lookups: &'a Lookups,
    ) -> Self {
        Self { semaphore, permit: Cell::new(Some(permit)), lookups, copy_guard: Cell::new(None) }
    }

    pub fn hold_up_copies(&self, guard: OwnedMutexGuard<()>) {
        self.copy_guard.set(Some(guard));
    }

    pub fn start_lookup(&self) -> Lookup<'a> {
        let number = self.lookups.started.get() + 1;
        self.lookups.started.set(number);
        self.lookups.unfinished.borrow_mut().insert(number);
        Lookup { lookups: self.lookups, number }
    }

    /// Let other tasks go first: those whose lookup has started finish it, with
    /// the restore that follows, and those that are ready to run get their turn.
    /// Returns right away once the graph has stopped.
    pub async fn give_up(&self) {
        // Copies that wait for this one have turns that this one may wait for.
        let copies = self.copy_guard.take().map(|guard| Arc::clone(OwnedMutexGuard::mutex(&guard)));
        self.permit.take();
        self.lookups.wait_for_started().await;
        // The semaphore is fair, so this waits behind the tasks that are ready.
        self.permit.set(Arc::clone(&self.semaphore).acquire_owned().await.ok());
        // One of those can still be restoring files if another task made room for
        // this one. Each lookup that has started has its own permit, so this can
        // wait for them while it keeps the one it just got.
        self.lookups.wait_for_started().await;
        if let Some(copies) = copies {
            self.copy_guard.set(Some(copies.lock_owned().await));
        }
    }
}

#[cfg(test)]
mod tests {
    use std::pin::pin;

    use futures_util::FutureExt as _;

    use super::*;

    fn turn<'a>(semaphore: &Arc<Semaphore>, lookups: &'a Lookups) -> Turn<'a> {
        let permit = Arc::clone(semaphore).try_acquire_owned().unwrap();
        Turn::new(Arc::clone(semaphore), permit, lookups)
    }

    #[test]
    fn waits_for_lookups_that_have_started() {
        let (semaphore, lookups) = (Arc::new(Semaphore::new(3)), Lookups::default());
        let (first, second, third) =
            (turn(&semaphore, &lookups), turn(&semaphore, &lookups), turn(&semaphore, &lookups));
        let started = [second.start_lookup(), third.start_lookup()];
        let mut given_up = pin!(first.give_up());
        assert!(given_up.as_mut().now_or_never().is_none());

        for lookup in started {
            assert!(given_up.as_mut().now_or_never().is_none());
            drop(lookup);
        }
        assert!(given_up.as_mut().now_or_never().is_some());
    }

    #[test]
    fn later_lookups_do_not_prolong_a_wait() {
        let (semaphore, lookups) = (Arc::new(Semaphore::new(2)), Lookups::default());
        let (first, second) = (turn(&semaphore, &lookups), turn(&semaphore, &lookups));
        let started = first.start_lookup();
        let mut wait = pin!(lookups.wait_for_started());
        assert!(wait.as_mut().now_or_never().is_none());
        let _later = second.start_lookup();
        drop(started);
        assert!(wait.now_or_never().is_some());
    }

    #[expect(clippy::significant_drop_tightening, reason = "a turn that ends lets others go")]
    #[test]
    fn waits_for_tasks_that_are_ready() {
        let (semaphore, lookups) = (Arc::new(Semaphore::new(1)), Lookups::default());
        let first = turn(&semaphore, &lookups);
        let mut ready = pin!(Arc::clone(&semaphore).acquire_owned());
        assert!(ready.as_mut().now_or_never().is_none());

        let mut given_up = pin!(first.give_up());
        assert!(given_up.as_mut().now_or_never().is_none());
        let permit = ready.now_or_never().unwrap().unwrap();
        assert!(given_up.as_mut().now_or_never().is_none());
        drop(permit);
        assert!(given_up.now_or_never().is_some());
        assert_eq!(semaphore.available_permits(), 0);
    }

    #[expect(clippy::significant_drop_tightening, reason = "a turn that ends lets others go")]
    #[test]
    fn waits_for_lookups_of_tasks_that_went_first() {
        let (semaphore, lookups) = (Arc::new(Semaphore::new(2)), Lookups::default());
        let (first, second) = (turn(&semaphore, &lookups), turn(&semaphore, &lookups));
        let mut ready = pin!(Arc::clone(&semaphore).acquire_owned());
        assert!(ready.as_mut().now_or_never().is_none());

        let mut given_up = pin!(first.give_up());
        assert!(given_up.as_mut().now_or_never().is_none());
        let permit = ready.now_or_never().unwrap().unwrap();
        let ready = Turn::new(Arc::clone(&semaphore), permit, &lookups);
        let lookup = ready.start_lookup();
        // There's room for the first task again, but not all files are back.
        drop(second);
        assert!(given_up.as_mut().now_or_never().is_none());
        drop(lookup);
        assert!(given_up.now_or_never().is_some());
    }

    #[test]
    fn returns_once_the_graph_has_stopped() {
        let (semaphore, lookups) = (Arc::new(Semaphore::new(1)), Lookups::default());
        let first = turn(&semaphore, &lookups);
        semaphore.close();
        assert!(first.give_up().now_or_never().is_some());
        drop(first);
    }
}
