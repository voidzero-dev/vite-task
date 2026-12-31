//! Runs work on many files, on more threads while the file system is slow.
//!
//! On a local disk, reading files keeps the CPU busy, so more threads than
//! cores don't help. On a network drive or a folder shared with a container,
//! the threads mostly wait, and many of them can wait at the same time. Which
//! one it is shows in how long the first files take.

use std::{
    ops::ControlFlow,
    panic,
    sync::{
        LazyLock, Mutex, PoisonError,
        atomic::{AtomicUsize, Ordering::Relaxed},
    },
    thread::{self, Scope, ScopedJoinHandle},
    time::{Duration, Instant},
};

/// How long one thread works alone with [`Start::Alone`]. The files of a small
/// task are done by then, sooner than other threads could take any of them.
const ALONE: Duration = Duration::from_micros(100);

/// Threads are added once two files in a row take this long and the thread
/// spent most of the second one waiting. A small file on a local disk takes 5 to
/// 10 us.
const SLOW_FILE: Duration = Duration::from_micros(250);

/// How many files are read between two looks at the clock while they're fast. A
/// look can take as long as a tenth of the rest of the work for a file that
/// another task has read already.
const FAST_FILES_PER_LOOK: usize = 8;

/// How many threads are added at most, for all tasks together.
const MAX_ADDED_THREADS: usize = 32;

/// [`MAX_ADDED_THREADS`], or fewer if this process can't have many files open.
/// Each thread has up to two: a folder is opened a second time to list it. If
/// there were too many, opening a file would fail, and it would count as
/// missing.
#[cfg(unix)]
fn max_added_threads() -> usize {
    use nix::sys::resource::{Resource, getrlimit};

    let open_files = getrlimit(Resource::RLIMIT_NOFILE).map_or(0, |(soft, _)| soft);
    usize::try_from(open_files / 8).unwrap_or(usize::MAX).min(MAX_ADDED_THREADS)
}

/// Windows has no low limit on open files.
#[cfg(windows)]
const fn max_added_threads() -> usize {
    MAX_ADDED_THREADS
}

/// How the work starts.
#[derive(Clone, Copy, PartialEq, Eq)]
pub enum Start {
    /// On one thread, and on others only if that takes long.
    Alone,
    /// On all threads of Rayon's pool.
    Together,
}

/// Runs `work` on every item, until it breaks for one. Returns the results,
/// without the `None`s, in the order of `items`, up to and including the first
/// one that `work` broke for. That is the same on any number of threads.
///
/// No item after one that `work` broke for is started, but others can already
/// be running, and are waited for.
pub fn filter_map_files<T: Sync, R: Send>(
    items: &[T],
    start: Start,
    work: impl Fn(&T) -> ControlFlow<R, Option<R>> + Sync,
) -> Vec<R> {
    static ADDED_THREADS: LazyLock<AddedThreads> =
        LazyLock::new(|| AddedThreads::new(max_added_threads()));
    let clock = Clock { slow_file: SLOW_FILE, cpu_time: thread_cpu_time };
    map_with(items, start, work, clock, &ADDED_THREADS)
}

/// Runs `work` on every item, until it fails for one. Returns the results in the
/// order of `items`, or the error of the first item that `work` failed for, as
/// [`filter_map_files`] does.
pub fn try_filter_map_files<T: Sync, R: Send, E: Send>(
    items: &[T],
    start: Start,
    work: impl Fn(&T) -> Result<Option<R>, E> + Sync,
) -> Result<Vec<R>, E> {
    filter_map_files(items, start, |item| match work(item) {
        Ok(result) => ControlFlow::Continue(result.map(Ok)),
        Err(error) => ControlFlow::Break(Err(error)),
    })
    .into_iter()
    .collect()
}

fn map_with<T: Sync, R: Send>(
    items: &[T],
    start: Start,
    work: impl Fn(&T) -> ControlFlow<R, Option<R>> + Sync,
    clock: Clock,
    added_threads: &AddedThreads,
) -> Vec<R> {
    let queue = Queue {
        items,
        work,
        next: AtomicUsize::new(0),
        end: AtomicUsize::new(items.len()),
        results: Mutex::default(),
    };
    let mut results = Vec::new();
    let mut pace = Pace::new(clock);
    while start == Start::Alone && !pace.is_slow && pace.elapsed() < ALONE {
        if !queue.run_next(&mut results) {
            return queue.finish(results);
        }
        pace.file_done();
    }

    rayon::in_place_scope(|pool| {
        if !pace.is_slow {
            for _ in 1..rayon::current_num_threads().min(queue.remaining()) {
                pool.spawn(|_| queue.run_while(|| true));
            }
        }
        thread::scope(|scope| {
            let mut handles = Vec::new();
            loop {
                if pace.is_slow {
                    added_threads.add_to(&queue, scope, &mut handles);
                }
                if !queue.run_next(&mut results) {
                    break;
                }
                pace.file_done();
            }
            for handle in handles {
                handle.join().unwrap_or_else(|panic| panic::resume_unwind(panic));
            }
        });
    });
    queue.finish(results)
}

/// The items, which any number of threads take one after another.
struct Queue<'a, T, R, F> {
    items: &'a [T],
    work: F,
    next: AtomicUsize,
    /// Items from this index on don't have to be started: there are none, or
    /// `work` broke for this one.
    end: AtomicUsize,
    /// What the threads other than the first have done.
    results: Mutex<Vec<(usize, R)>>,
}

impl<T: Sync, R: Send, F: Fn(&T) -> ControlFlow<R, Option<R>> + Sync> Queue<'_, T, R, F> {
    /// Runs the next item. Returns `false` if there is none.
    fn run_next(&self, results: &mut Vec<(usize, R)>) -> bool {
        let index = self.next.fetch_add(1, Relaxed);
        if index >= self.end.load(Relaxed) {
            return false;
        }
        let result = match (self.work)(&self.items[index]) {
            ControlFlow::Continue(result) => result,
            ControlFlow::Break(result) => {
                self.end.fetch_min(index, Relaxed);
                Some(result)
            }
        };
        results.extend(result.map(|result| (index, result)));
        true
    }

    /// Runs items until there are no more, or `may_continue` returns `false`.
    fn run_while(&self, may_continue: impl Fn() -> bool) {
        let mut results = Vec::new();
        while may_continue() && self.run_next(&mut results) {}
        self.results.lock().unwrap_or_else(PoisonError::into_inner).append(&mut results);
    }

    fn remaining(&self) -> usize {
        self.end.load(Relaxed).saturating_sub(self.next.load(Relaxed))
    }

    /// All results in order, given those of the first thread.
    fn finish(self, mut results: Vec<(usize, R)>) -> Vec<R> {
        results.append(&mut self.results.into_inner().unwrap_or_else(PoisonError::into_inner));
        // Threads can have finished later items than the one `work` broke for.
        let end = self.end.into_inner();
        results.retain(|(index, _)| *index <= end);
        results.sort_unstable_by_key(|(index, _)| *index);
        results.into_iter().map(|(_, result)| result).collect()
    }
}

/// How fast the first thread gets through the files.
struct Pace {
    clock: Clock,
    start: Instant,
    last_look: Instant,
    /// How many files are left until the next look at the clock.
    until_look: usize,
    /// The CPU time at the last look, if the file before it was slow.
    cpu_time: Option<Duration>,
    is_slow: bool,
}

/// What tells slow files from others. Differs in tests.
#[derive(Clone, Copy)]
struct Clock {
    slow_file: Duration,
    /// How long this thread has run on a CPU, or `None` if there's no telling.
    cpu_time: fn() -> Option<Duration>,
}

impl Pace {
    fn new(clock: Clock) -> Self {
        let start = Instant::now();
        Self { clock, start, last_look: start, until_look: 1, cpu_time: None, is_slow: false }
    }

    fn file_done(&mut self) {
        self.until_look -= 1;
        if self.until_look > 0 {
            return;
        }
        let now = Instant::now();
        let elapsed = now - self.last_look;
        self.last_look = now;
        if elapsed < self.clock.slow_file {
            (self.until_look, self.cpu_time, self.is_slow) = (FAST_FILES_PER_LOOK, None, false);
            return;
        }
        // One slow file can also mean that the thread was interrupted, and a
        // big one keeps the CPU busy.
        let cpu_time = (self.clock.cpu_time)();
        self.is_slow = self
            .cpu_time
            .zip(cpu_time)
            .is_some_and(|(before, after)| after.saturating_sub(before) * 2 <= elapsed);
        (self.until_look, self.cpu_time) = (1, cpu_time);
    }

    /// The time from the start to the last look.
    fn elapsed(&self) -> Duration {
        self.last_look - self.start
    }
}

#[cfg(unix)]
fn thread_cpu_time() -> Option<Duration> {
    nix::time::clock_gettime(nix::time::ClockId::CLOCK_THREAD_CPUTIME_ID).ok().map(Duration::from)
}

/// Windows only counts CPU time in steps that are far longer than most files
/// take, so no threads are added there.
#[cfg(windows)]
const fn thread_cpu_time() -> Option<Duration> {
    None
}

/// The threads added on slow file systems. They end with the work they were
/// added for, so that they don't count against the limits of the tasks'
/// processes while those run.
struct AddedThreads {
    running: AtomicUsize,
    limit: AtomicUsize,
}

impl AddedThreads {
    const fn new(limit: usize) -> Self {
        Self { running: AtomicUsize::new(0), limit: AtomicUsize::new(limit) }
    }

    /// Starts as many threads for `queue` as it has items for and the limit
    /// allows.
    fn add_to<'scope, T: Sync, R: Send, F: Fn(&T) -> ControlFlow<R, Option<R>> + Sync>(
        &'scope self,
        queue: &'scope Queue<'_, T, R, F>,
        scope: &'scope Scope<'scope, '_>,
        handles: &mut Vec<ScopedJoinHandle<'scope, ()>>,
    ) {
        while handles.len() < queue.remaining()
            && let Some(running) = self.take()
        {
            let spawned =
                thread::Builder::new().name("file-worker".into()).spawn_scoped(scope, || {
                    let running = running;
                    queue.run_while(|| running.is_within_limit());
                });
            match spawned {
                Ok(handle) => handles.push(handle),
                Err(_) => self.lower_limit(),
            }
        }
    }

    /// The system doesn't allow more threads. The tasks' processes need some
    /// too, so half of the added ones end now, and no others are added.
    fn lower_limit(&self) {
        self.limit.fetch_min(self.running.load(Relaxed) / 2, Relaxed);
    }

    /// Counts one more thread as running, unless the limit is reached.
    fn take(&self) -> Option<RunningThread<'_>> {
        self.running
            .try_update(Relaxed, Relaxed, |running| {
                (running < self.limit.load(Relaxed)).then_some(running + 1)
            })
            .is_ok()
            .then(|| RunningThread(self))
    }
}

/// Counts an added thread as running until it's dropped.
struct RunningThread<'a>(&'a AddedThreads);

impl RunningThread<'_> {
    /// Whether the thread can go on, now that the limit may be lower.
    fn is_within_limit(&self) -> bool {
        self.0.running.load(Relaxed) <= self.0.limit.load(Relaxed)
    }
}

impl Drop for RunningThread<'_> {
    fn drop(&mut self) {
        self.0.running.fetch_sub(1, Relaxed);
    }
}

#[cfg(test)]
mod tests {
    use std::{collections::BTreeSet, sync::Barrier};

    use super::*;

    /// The thread waits for every file, so threads are added.
    const SLOW: Clock = Clock { slow_file: Duration::ZERO, cpu_time: || Some(Duration::ZERO) };
    /// No file is slow, so only Rayon's threads take part.
    const FAST: Clock = Clock { slow_file: Duration::MAX, cpu_time: || None };

    /// Runs `check` with [`map_with`]'s arguments for every kind of threads.
    fn on_every_kind_of_threads(check: impl Fn(Start, Clock, &AddedThreads)) {
        for start in [Start::Alone, Start::Together] {
            for (clock, limit) in [(FAST, 0), (SLOW, 0), (SLOW, 1), (SLOW, 8)] {
                check(start, clock, &AddedThreads::new(limit));
            }
        }
    }

    #[test]
    fn results_are_in_the_order_of_the_items() {
        for len in [0, 1, 2, 3, 10_000] {
            let items: Vec<usize> = (0..len).collect();
            on_every_kind_of_threads(|start, clock, added_threads| {
                let results = map_with(
                    &items,
                    start,
                    |item| ControlFlow::Continue((item % 3 != 0).then_some(item * 2)),
                    clock,
                    added_threads,
                );
                let expected: Vec<_> =
                    items.iter().filter(|item| *item % 3 != 0).map(|item| item * 2).collect();
                assert_eq!(results, expected);
            });
        }
    }

    /// Whichever thread breaks first, the first item in the list counts.
    #[test]
    fn results_end_with_the_first_item_that_breaks() {
        let items: Vec<usize> = (0..10_000).collect();
        on_every_kind_of_threads(|start, clock, added_threads| {
            for first in [0, 1, 2, 777, 9_999] {
                let results = map_with(
                    &items,
                    start,
                    |&item| {
                        if item >= first {
                            ControlFlow::Break(item)
                        } else {
                            ControlFlow::Continue(Some(item))
                        }
                    },
                    clock,
                    added_threads,
                );
                assert_eq!(results, items[..=first]);
            }
        });
    }

    #[test]
    fn error_of_the_first_item_that_fails_is_returned() {
        let items: Vec<usize> = (0..10_000).collect();
        let fail_from = |first| {
            try_filter_map_files(&items, Start::Alone, |&item| {
                if item >= first { Err(item) } else { Ok(Some(item)) }
            })
        };
        assert_eq!(fail_from(5_000), Err(5_000));
        assert_eq!(fail_from(items.len()).as_ref(), Ok(&items));
    }

    /// The items after the first ones wait for each other in groups of as many
    /// threads as there have to be, so this never ends with fewer.
    #[test]
    fn threads_are_added_up_to_the_limit() {
        const THREADS: usize = 4;
        // How many it takes to tell that the files are slow.
        const ALONE_ITEMS: usize = 2;
        let added_threads = AddedThreads::new(THREADS - 1);
        let items: Vec<usize> = (0..ALONE_ITEMS + THREADS * 50).collect();
        // The second time, the threads added the first time have ended.
        for _ in 0..2 {
            let barrier = Barrier::new(THREADS);
            let names = map_with(
                &items,
                Start::Alone,
                |&item| {
                    if item >= ALONE_ITEMS {
                        barrier.wait();
                    }
                    ControlFlow::Continue(Some(vt_str::format!("{:?}", thread::current().id())))
                },
                SLOW,
                &added_threads,
            );
            assert_eq!(names.into_iter().collect::<BTreeSet<_>>().len(), THREADS);
            assert_eq!(added_threads.running.load(Relaxed), 0);
        }
    }

    /// Two slow files in a row are needed, and most of the second one's time has
    /// to be waiting.
    #[test]
    fn only_waiting_for_files_counts_as_slow() {
        let is_slow_after = |clock, files| {
            let mut pace = Pace::new(clock);
            for _ in 0..files {
                pace.file_done();
            }
            pace.is_slow
        };
        assert!(!is_slow_after(SLOW, 1));
        assert!(is_slow_after(SLOW, 2));
        assert!(!is_slow_after(Clock { cpu_time: || None, ..SLOW }, 10));
        assert!(!is_slow_after(FAST, 100));

        // As if the thread never waited.
        let cpu_time = || {
            thread_local!(static START: Instant = Instant::now());
            Some(START.with(Instant::elapsed))
        };
        let mut pace = Pace::new(Clock { slow_file: Duration::from_micros(100), cpu_time });
        for _ in 0..10 {
            let start = Instant::now();
            while start.elapsed() < Duration::from_millis(1) {
                std::hint::spin_loop();
            }
            pace.file_done();
            assert!(!pace.is_slow);
        }
    }

    #[test]
    fn half_of_the_threads_end_once_no_more_can_be_started() {
        let added_threads = AddedThreads::new(5);
        let mut running: Vec<_> = std::iter::from_fn(|| added_threads.take()).collect();
        assert_eq!(running.len(), 5);
        assert!(running[0].is_within_limit());

        added_threads.lower_limit();
        while !running[0].is_within_limit() {
            running.pop();
        }
        assert_eq!(running.len(), 2);
        assert!(added_threads.take().is_none());
        drop(running);
        assert_eq!(std::iter::from_fn(|| added_threads.take()).collect::<Vec<_>>().len(), 2);
    }
}
