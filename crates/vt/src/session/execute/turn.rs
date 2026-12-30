//! A task's turn to run, which it can give up until other tasks may have
//! restored files that its cached result needs.
//!
//! On a clean checkout with the cache kept, tasks that run at the same time are
//! looked up at the same time. If a linter lists a package folder that a build
//! makes `dist` in, its cached result can be from when `dist` was there. It
//! misses if it's looked up before the build's cached outputs are restored,
//! although it would hit a moment later. Running it doesn't help the next clean
//! checkout: by the time it lists the folder, `dist` is back.
//!
//! So the task waits while others are looked up and restored in its turn. That
//! mostly takes milliseconds, but running a task or asking a remote cache can
//! take much longer. A task about to do that lets one that waits go first.

use std::{
    cell::{Cell, RefCell},
    collections::{BTreeMap, VecDeque},
    sync::Arc,
    time::Duration,
};

use tokio::{
    sync::{Notify, OwnedMutexGuard, OwnedSemaphorePermit, Semaphore, oneshot},
    time::{Instant, timeout_at},
};

/// The tasks of a run that are being looked up in the cache or whose outputs are
/// being restored. A run schedules its tasks on one thread, so they share this
/// without locks.
#[derive(Default)]
pub struct Lookups {
    started: Cell<u64>,
    /// The numbers, counted by `started`, of those that haven't finished, and
    /// whether each asks a remote cache.
    unfinished: RefCell<BTreeMap<u64, bool>>,
    finished: Notify,
}

impl Lookups {
    /// Wait until the lookups that have started by now, and the restores that
    /// follow them, have finished. From `patience_ends` on, those that ask a
    /// remote cache don't count.
    async fn wait_for_started(&self, patience_ends: Instant) {
        let last = self.started.get();
        loop {
            let is_patient = Instant::now() < patience_ends;
            let (mut any, mut any_local) = (false, false);
            for &asks_remote in self.unfinished.borrow().range(..=last).map(|(_, remote)| remote) {
                any = true;
                any_local |= !asks_remote;
            }
            // No other task runs between the check and the wait, so none can
            // finish unnoticed in between.
            let finished = self.finished.notified();
            if any_local {
                finished.await;
            } else if any && is_patient {
                let _ = timeout_at(patience_ends, finished).await;
            } else {
                return;
            }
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

/// The turns of the tasks of one graph: as many at a time as the concurrency
/// limit allows.
pub struct Turns {
    semaphore: Arc<Semaphore>,
    /// The tasks that have given up their turn, the first one first. One that
    /// has got a turn again doesn't listen anymore.
    waiting: RefCell<VecDeque<Waiting>>,
}

struct Waiting {
    permit: oneshot::Sender<OwnedSemaphorePermit>,
    /// Until when it lets others start to ask a remote cache first.
    lets_ask_until: Instant,
}

/// What a task is about to do in its turn that can take long.
#[derive(Clone, Copy, PartialEq, Eq)]
pub enum LongStep {
    AskRemote,
    Run,
}

impl Turns {
    pub fn new(concurrency_limit: usize) -> Self {
        let permits = concurrency_limit.min(Semaphore::MAX_PERMITS);
        Self { semaphore: Arc::new(Semaphore::new(permits)), waiting: RefCell::default() }
    }

    /// Wait for a turn. Returns `None` once the graph has stopped.
    pub async fn start<'a>(&'a self, lookups: &'a Lookups) -> Option<Turn<'a>> {
        let permit = Arc::clone(&self.semaphore).acquire_owned().await.ok()?;
        let (permit, copy_guard) = (Cell::new(Some(permit)), Cell::new(None));
        Some(Turn { turns: self, permit, lookups, has_waited: Cell::new(false), copy_guard })
    }

    /// The task that goes before another one's `step`, if one does.
    fn take_waiting(&self, step: LongStep) -> Option<Waiting> {
        let now = Instant::now();
        let mut waiting = self.waiting.borrow_mut();
        waiting.retain(|task| !task.permit.is_closed());
        let goes_first = |task: &Waiting| step == LongStep::Run || task.lets_ask_until <= now;
        waiting.iter().position(goes_first).and_then(|next| waiting.remove(next))
    }

    /// The graph has stopped: nobody gets a turn anymore.
    pub fn stop(&self) {
        self.semaphore.close();
    }
}

/// A task's turn: a permit of its graph's semaphore.
pub struct Turn<'a> {
    turns: &'a Turns,
    /// `None` while the task has given up its turn, or once the graph has
    /// stopped.
    permit: Cell<Option<OwnedSemaphorePermit>>,
    lookups: &'a Lookups,
    /// Whether the task has given up its turn, other than to ask a remote cache.
    has_waited: Cell<bool>,
    /// Holds up the other copies of the task (see [`ExecutionCache::lock_task`]).
    ///
    /// [`ExecutionCache::lock_task`]: crate::session::cache::ExecutionCache::lock_task
    copy_guard: Cell<Option<OwnedMutexGuard<()>>>,
}

impl<'a> Turn<'a> {
    pub fn hold_up_copies(&self, guard: OwnedMutexGuard<()>) {
        self.copy_guard.set(Some(guard));
    }

    pub fn start_lookup(&self) -> Lookup<'a> {
        self.start(false)
    }

    /// Start a lookup that asks a remote cache.
    pub fn start_remote_lookup(&self) -> Lookup<'a> {
        self.start(true)
    }

    fn start(&self, asks_remote: bool) -> Lookup<'a> {
        let number = self.lookups.started.get() + 1;
        self.lookups.started.set(number);
        self.lookups.unfinished.borrow_mut().insert(number, asks_remote);
        Lookup { lookups: self.lookups, number }
    }

    /// Whether the task has given up its turn, which it does only once.
    pub const fn has_waited(&self) -> bool {
        self.has_waited.get()
    }

    /// Give up the turn until other tasks may have restored files. Those that are
    /// ready get their turn, and lookups that have started finish, with the
    /// restores that follow. If another task lets this one go first (see
    /// [`Self::let_waiting_go_first`]), it doesn't wait for those that are ready.
    /// This ends right away once the graph has stopped.
    ///
    /// `patience` is how long it waits for others that ask a remote cache. Those
    /// that haven't started to can do so first only if `lets_ask`: with a slow
    /// remote cache, they can take up all turns for much longer than that.
    pub async fn give_up(&self, patience: Duration, lets_ask: bool) {
        self.has_waited.set(true);
        self.wait(patience, lets_ask, || drop(self.permit.take())).await;
    }

    /// Before `step`, give the turn to the task that waits the longest, if one
    /// does and hasn't the patience for it, and wait for another turn. Returns
    /// whether it did: the task's copies can have run meanwhile.
    pub async fn let_waiting_go_first(&self, step: LongStep) -> bool {
        if self.has_waited.get() {
            return false;
        }
        let Some(next) = self.turns.take_waiting(step) else {
            return false;
        };
        self.has_waited.set(step == LongStep::Run);
        let hand_over = || {
            if let Some(permit) = self.permit.take() {
                // If it has just got another one, this one is for anyone.
                let _ = next.permit.send(permit);
            }
        };
        self.wait(Duration::ZERO, false, hand_over).await;
        true
    }

    /// Wait for another turn after `give_away` gave this one away.
    async fn wait(&self, patience: Duration, lets_ask: bool, give_away: impl FnOnce()) {
        let now = Instant::now();
        let patience_ends = now + patience;
        let lets_ask_until = if lets_ask { patience_ends } else { now };
        let (sender, handed_over) = oneshot::channel();
        // Copies that wait for this one have turns that this one may wait for.
        let copies = self.copy_guard.take().map(|guard| Arc::clone(OwnedMutexGuard::mutex(&guard)));
        give_away();
        self.turns.waiting.borrow_mut().push_back(Waiting { permit: sender, lets_ask_until });
        let queued = async {
            self.lookups.wait_for_started(patience_ends).await;
            // The semaphore is fair, so this waits behind the tasks that are ready.
            let permit = Arc::clone(&self.turns.semaphore).acquire_owned().await.ok();
            // One of those can still be restoring files if another task made room
            // for this one. Each lookup that has started has its own permit, so
            // this can wait for them while it keeps the one it just got.
            self.lookups.wait_for_started(patience_ends).await;
            permit
        };
        self.permit.set(tokio::select! {
            Ok(permit) = handed_over => {
                // Others can still be restoring files, but now it has its turn.
                self.lookups.wait_for_started(patience_ends).await;
                Some(permit)
            }
            permit = queued => permit,
        });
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

    fn start<'a>(turns: &'a Turns, lookups: &'a Lookups) -> Turn<'a> {
        turns.start(lookups).now_or_never().unwrap().unwrap()
    }

    #[test]
    fn waits_for_lookups_that_have_started() {
        let (turns, lookups) = (Turns::new(3), Lookups::default());
        let (first, second, third) =
            (start(&turns, &lookups), start(&turns, &lookups), start(&turns, &lookups));
        let started = [second.start_lookup(), third.start_lookup()];
        let mut given_up = pin!(first.give_up(Duration::ZERO, false));
        for lookup in started {
            assert!(given_up.as_mut().now_or_never().is_none());
            drop(lookup);
        }
        assert!(given_up.as_mut().now_or_never().is_some());
    }

    #[test]
    fn later_lookups_do_not_prolong_a_wait() {
        let (turns, lookups) = (Turns::new(2), Lookups::default());
        let (first, second) = (start(&turns, &lookups), start(&turns, &lookups));
        let started = first.start_lookup();
        let mut wait = pin!(lookups.wait_for_started(Instant::now()));
        assert!(wait.as_mut().now_or_never().is_none());
        let _later = second.start_lookup();
        drop(started);
        assert!(wait.now_or_never().is_some());
    }

    #[test]
    #[expect(clippy::significant_drop_tightening, reason = "a turn that ends lets others go")]
    fn waits_for_tasks_that_are_ready() {
        let (turns, lookups) = (Turns::new(1), Lookups::default());
        let first = start(&turns, &lookups);
        let mut ready = pin!(turns.start(&lookups));
        assert!(ready.as_mut().now_or_never().is_none());

        let mut given_up = pin!(first.give_up(Duration::ZERO, false));
        assert!(given_up.as_mut().now_or_never().is_none());
        let ready = ready.now_or_never().unwrap().unwrap();
        assert!(given_up.as_mut().now_or_never().is_none());
        drop(ready);
        assert!(given_up.now_or_never().is_some());
        assert_eq!(turns.semaphore.available_permits(), 0);
    }

    #[test]
    #[expect(clippy::significant_drop_tightening, reason = "a turn that ends lets others go")]
    fn waits_for_lookups_of_tasks_that_went_first() {
        let (turns, lookups) = (Turns::new(2), Lookups::default());
        let (first, second) = (start(&turns, &lookups), start(&turns, &lookups));
        let mut ready = pin!(turns.start(&lookups));
        assert!(ready.as_mut().now_or_never().is_none());

        let mut given_up = pin!(first.give_up(Duration::ZERO, false));
        assert!(given_up.as_mut().now_or_never().is_none());
        let ready = ready.now_or_never().unwrap().unwrap();
        let lookup = ready.start_lookup();
        // There's room for the first task again, but not all files are back.
        drop(second);
        assert!(given_up.as_mut().now_or_never().is_none());
        drop(lookup);
        assert!(given_up.now_or_never().is_some());
    }

    /// Running takes long, so the task that was ready before goes first.
    #[test]
    #[expect(clippy::significant_drop_tightening, reason = "a turn that ends lets others go")]
    fn task_that_runs_lets_a_waiting_one_go_first() {
        let (turns, lookups) = (Turns::new(1), Lookups::default());
        let first = start(&turns, &lookups);
        let mut second = pin!(turns.start(&lookups));
        let mut third = pin!(turns.start(&lookups));
        assert!(second.as_mut().now_or_never().is_none());
        assert!(third.as_mut().now_or_never().is_none());
        let mut given_up = pin!(first.give_up(Duration::ZERO, false));
        assert!(given_up.as_mut().now_or_never().is_none());

        let second = second.now_or_never().unwrap().unwrap();
        {
            let mut makes_way = pin!(second.let_waiting_go_first(LongStep::Run));
            assert!(makes_way.as_mut().now_or_never().is_none());
            assert!(third.as_mut().now_or_never().is_none());
            assert!(given_up.now_or_never().is_some());
            // The second one is next once another task is about to run.
            drop(first.permit.take());
            let third = third.now_or_never().unwrap().unwrap();
            let mut third_makes_way = pin!(third.let_waiting_go_first(LongStep::Run));
            assert!(third_makes_way.as_mut().now_or_never().is_none());
            assert_eq!(makes_way.now_or_never(), Some(true));
        }
        // It doesn't wait again.
        assert_eq!(second.let_waiting_go_first(LongStep::Run).now_or_never(), Some(false));
    }

    #[test]
    fn runs_at_once_if_none_waits() {
        let (turns, lookups) = (Turns::new(1), Lookups::default());
        let first = start(&turns, &lookups);
        first.give_up(Duration::ZERO, false).now_or_never().unwrap();
        drop(first);
        let second = start(&turns, &lookups);
        assert_eq!(second.let_waiting_go_first(LongStep::Run).now_or_never(), Some(false));
        assert_eq!(turns.semaphore.available_permits(), 0);
    }

    /// Asking a remote cache can take long too, but it can also bring back the
    /// files, so a task with patience lets others do it.
    #[tokio::test]
    async fn remote_lookups_go_first_until_patience_ends() {
        let (turns, lookups) = (Turns::new(2), Lookups::default());
        let (first, second) = (start(&turns, &lookups), start(&turns, &lookups));
        let mut third = pin!(turns.start(&lookups));
        assert!(third.as_mut().now_or_never().is_none());
        let asking = second.start_remote_lookup();

        let mut patient = pin!(first.give_up(Duration::from_secs(3600), true));
        assert!(patient.as_mut().now_or_never().is_none());
        let third = third.now_or_never().unwrap().unwrap();
        let asks = third.let_waiting_go_first(LongStep::AskRemote);
        assert_eq!(asks.now_or_never(), Some(false));
        drop(third);
        assert!(patient.as_mut().now_or_never().is_none());
        drop(asking);
        assert!(patient.now_or_never().is_some());

        let _asking = second.start_remote_lookup();
        first.give_up(Duration::from_millis(1), true).await;
    }

    /// Getting a turn early is no reason to run while others restore files.
    #[tokio::test]
    #[expect(clippy::significant_drop_tightening, reason = "a turn that ends lets others go")]
    async fn waits_for_remote_lookups_in_a_turn_it_was_given() {
        let (turns, lookups) = (Turns::new(2), Lookups::default());
        let (first, second) = (start(&turns, &lookups), start(&turns, &lookups));
        let mut third = pin!(turns.start(&lookups));
        assert!(third.as_mut().now_or_never().is_none());
        let asking = second.start_remote_lookup();
        let mut given_up = pin!(first.give_up(Duration::from_secs(3600), false));
        assert!(given_up.as_mut().now_or_never().is_none());

        let third = third.now_or_never().unwrap().unwrap();
        assert!(third.let_waiting_go_first(LongStep::AskRemote).now_or_never().is_none());
        assert!(given_up.as_mut().now_or_never().is_none());
        drop(asking);
        assert!(given_up.now_or_never().is_some());
    }

    #[test]
    #[expect(clippy::significant_drop_tightening, reason = "a turn that ends lets others go")]
    fn remote_lookups_do_not_go_first_without_patience() {
        let (turns, lookups) = (Turns::new(2), Lookups::default());
        let (first, second) = (start(&turns, &lookups), start(&turns, &lookups));
        let _asking = second.start_remote_lookup();
        assert!(first.give_up(Duration::ZERO, false).now_or_never().is_some());

        let mut third = pin!(turns.start(&lookups));
        assert!(third.as_mut().now_or_never().is_none());
        let mut given_up = pin!(first.give_up(Duration::ZERO, false));
        assert!(given_up.as_mut().now_or_never().is_none());
        let third = third.now_or_never().unwrap().unwrap();
        assert!(third.let_waiting_go_first(LongStep::AskRemote).now_or_never().is_none());
        assert!(given_up.now_or_never().is_some());
    }

    #[test]
    fn returns_once_the_graph_has_stopped() {
        let (turns, lookups) = (Turns::new(1), Lookups::default());
        let first = start(&turns, &lookups);
        turns.stop();
        assert!(first.give_up(Duration::ZERO, false).now_or_never().is_some());
        drop(first);
    }
}
