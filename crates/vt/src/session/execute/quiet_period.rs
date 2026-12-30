//! Decides when a cache lookup may reuse what an earlier lookup of the same run
//! found, instead of looking at the files again.
//!
//! A quiet period is a stretch of a run in which the run itself changes no
//! file: no task's process is running and no outputs are being restored. This
//! is the whole rule, which [`Moment::may_reuse`] implements:
//!
//! > A lookup may reuse what was found in the quiet period it started in, unless
//! > that was more than [`MAX_AGE`] before it started.
//!
//! So a lookup sees every change that a task or a restore finished before the
//! lookup started, whatever threads they run on.
//!
//! # What ends a period
//!
//! Work that can change files holds a [`ChangingFiles`]. There is no quiet
//! period while one exists, and a new one starts after the last is dropped. The
//! functions that do such work take one as an argument, so it can't be
//! forgotten:
//!
//! - Those in [`super::spawn`] that start a process. They cover every command,
//!   cached or not, and a `vp run` that is a process of its own. The process
//!   holds it until it exited and its output was read to the end.
//! - The one in [`crate::session::cache::archive`] that restores outputs.
//!
//! Built-in commands run without a process. `InProcessExecution::changes_files`
//! says whether one needs it.
//!
//! What `vp run` writes to the folder of the task cache doesn't count.
//!
//! # Changes by other programs
//!
//! An editor, or a process that a task left running, can change a file in a
//! quiet period. A lookup that starts less than [`MAX_AGE`] later may not see
//! it. Without reuse, a lookup sees such a change if it comes before the lookup
//! starts, and maybe not if it comes later, so whether a run sees a file that is
//! changed during the run always depended on when it gets to the task. A run
//! still sees every change made before the run started, and the next run sees the
//! others, because no cache entry records what was reused. A task that waits for
//! the change is a process, which ends the period.

use std::{
    sync::{Arc, Mutex, MutexGuard, PoisonError},
    time::{Duration, Instant},
};

/// Limits how long a change by another program can go unnoticed.
const MAX_AGE: Duration = Duration::from_millis(250);

/// Tells the quiet periods of a run apart. See the module documentation.
#[derive(Debug, Clone, Default)]
pub struct QuietPeriods(Arc<Mutex<State>>);

/// When a lookup started, or when it looked at a file, in a quiet period.
#[derive(Debug, Clone, Copy)]
pub struct Moment {
    /// The number of the quiet period in which the lookup started.
    period: u64,
    time: Instant,
}

/// Held by work that can change files. See the module documentation.
#[derive(Debug)]
pub struct ChangingFiles(QuietPeriods);

#[derive(Debug, Default)]
struct State {
    /// How many [`ChangingFiles`] there are.
    changing: usize,
    period: u64,
}

impl QuietPeriods {
    /// The start of a lookup, or `None` if files may be changing. Get it before
    /// the lookup looks at any file.
    pub fn start_lookup(&self) -> Option<Moment> {
        let state = self.lock();
        (state.changing == 0).then(|| Moment { period: state.period, time: Instant::now() })
    }

    /// Ends the quiet period until the result, and every other one, is dropped.
    #[must_use]
    pub fn start_changing_files(&self) -> ChangingFiles {
        self.lock().changing += 1;
        ChangingFiles(self.clone())
    }

    fn lock(&self) -> MutexGuard<'_, State> {
        self.0.lock().unwrap_or_else(PoisonError::into_inner)
    }
}

impl Drop for ChangingFiles {
    fn drop(&mut self) {
        let mut state = self.0.lock();
        state.changing -= 1;
        state.period += 1;
    }
}

impl Moment {
    /// Now, in the lookup that started at `self`. Get it before looking at a
    /// file. It keeps the period of the lookup, which may be over by now, and
    /// then no later lookup reuses what this one finds.
    pub fn now(self) -> Self {
        Self { time: Instant::now(), ..self }
    }

    /// Whether the lookup that started at `self` may reuse what an earlier
    /// lookup found by looking at a file at `found`.
    pub fn may_reuse(self, found: Self) -> bool {
        self.period == found.period && self.time.saturating_duration_since(found.time) <= MAX_AGE
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn findings_are_reused_until_they_are_too_old() {
        let found = QuietPeriods::default().start_lookup().unwrap();
        let after = |age| Moment { time: found.time + age, ..found };
        assert!(after(Duration::ZERO).may_reuse(found));
        assert!(after(MAX_AGE).may_reuse(found));
        assert!(!after(MAX_AGE + Duration::from_nanos(1)).may_reuse(found));
        // Another lookup can find something after this one started.
        assert!(found.may_reuse(after(MAX_AGE * 2)));
    }

    #[test]
    fn changing_files_ends_the_period() {
        let periods = QuietPeriods::default();
        let before = periods.start_lookup().unwrap();
        assert!(periods.start_lookup().unwrap().may_reuse(before));

        let changing_files = periods.start_changing_files();
        assert!(periods.start_lookup().is_none());
        drop(changing_files);
        let after = periods.start_lookup().unwrap();
        assert!(!after.may_reuse(before));
        // The lookup from before is still looking at files.
        assert!(!after.may_reuse(before.now()));
    }

    /// Tasks and restores can overlap, and end on any thread.
    #[test]
    fn no_period_starts_until_all_changes_are_done() {
        let periods = QuietPeriods::default();
        let (first, second) = (periods.start_changing_files(), periods.start_changing_files());
        std::thread::spawn(move || drop(first)).join().unwrap();
        assert!(periods.start_lookup().is_none());
        drop(second);
        assert!(periods.start_lookup().is_some());
    }
}
