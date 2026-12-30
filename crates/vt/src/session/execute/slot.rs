//! A task's place among the tasks that run at once.

use std::sync::{
    Arc,
    atomic::{AtomicUsize, Ordering},
};

use tokio::sync::{OwnedSemaphorePermit, Semaphore};

/// The number of downloads without a slot at once to begin with, and after a
/// large archive.
const MIN_SLOTLESS: usize = 2;

/// The most downloads without a slot at once.
const MAX_SLOTLESS: usize = 16;

/// How many more downloads can go without a slot after each small archive.
const GROWTH: usize = 4;

/// The size from which an archive is large: receiving and checking it takes
/// noticeable CPU time, rather than mostly waiting for the server.
const LARGE_ARCHIVE: u64 = 1 << 20;

/// Limits how many remote hits download their outputs without holding a slot.
///
/// Downloads of small archives spend their time waiting, so many can run next
/// to other tasks. Large ones would take CPU time away from those tasks, so few
/// can. An archive's size isn't known until it's downloaded, so the limit
/// follows the sizes seen so far. Any more downloads hold their slots.
#[derive(Debug)]
pub struct SlotlessDownloads {
    active: AtomicUsize,
    limit: AtomicUsize,
}

impl Default for SlotlessDownloads {
    fn default() -> Self {
        Self { active: AtomicUsize::new(0), limit: AtomicUsize::new(MIN_SLOTLESS) }
    }
}

impl SlotlessDownloads {
    /// Give up `slot` for a download until the returned guard is dropped, or
    /// return `None` if it has to hold the slot.
    pub fn start(&self, slot: &mut TaskSlot) -> Option<SlotlessDownload<'_>> {
        if self.active.load(Ordering::Relaxed) >= self.limit.load(Ordering::Relaxed) {
            return None;
        }
        self.active.fetch_add(1, Ordering::Relaxed);
        slot.release();
        Some(SlotlessDownload(&self.active))
    }

    /// Adapt the limit to an archive of `size` bytes that was downloaded.
    pub fn finished(&self, size: u64) {
        let limit = if size < LARGE_ARCHIVE {
            (self.limit.load(Ordering::Relaxed) + GROWTH).min(MAX_SLOTLESS)
        } else {
            MIN_SLOTLESS
        };
        self.limit.store(limit, Ordering::Relaxed);
    }
}

/// A download that holds no slot. See [`SlotlessDownloads::start`].
#[derive(Debug)]
pub struct SlotlessDownload<'a>(&'a AtomicUsize);

impl Drop for SlotlessDownload<'_> {
    fn drop(&mut self) {
        self.0.fetch_sub(1, Ordering::Relaxed);
    }
}

/// One of the places that a graph's concurrency limit allows. A task holds it
/// while it runs, but can give it up while it only waits for the network.
#[derive(Debug)]
pub struct TaskSlot {
    /// What the permit was acquired from, or `None` if it can't be given up.
    semaphore: Option<Arc<Semaphore>>,
    permit: Option<OwnedSemaphorePermit>,
}

impl TaskSlot {
    /// A slot for a task that no concurrency limit applies to.
    pub const fn unlimited() -> Self {
        Self { semaphore: None, permit: None }
    }

    /// Wait for a slot of a graph that runs up to `limit` tasks at once.
    /// Returns `None` if `semaphore` is closed. A limit of 1 asks for tasks to
    /// run one after another, so the slot is then never given up.
    pub async fn acquire(semaphore: Arc<Semaphore>, limit: usize) -> Option<Self> {
        let permit = Arc::clone(&semaphore).acquire_owned().await.ok()?;
        Some(Self { semaphore: (limit > 1).then_some(semaphore), permit: Some(permit) })
    }

    /// Let another task run until [`Self::reacquire`].
    pub fn release(&mut self) {
        if self.semaphore.is_some() {
            self.permit = None;
        }
    }

    /// Wait for a slot again if it was given up. Returns `false` if the
    /// semaphore is closed, which means that the graph has stopped.
    pub async fn reacquire(&mut self) -> bool {
        if self.permit.is_none()
            && let Some(semaphore) = &self.semaphore
        {
            self.permit = Arc::clone(semaphore).acquire_owned().await.ok();
            return self.permit.is_some();
        }
        true
    }
}

#[cfg(test)]
mod tests {
    #![expect(clippy::significant_drop_tightening, reason = "the slots are what's tested")]

    use super::*;

    #[tokio::test]
    async fn a_released_slot_lets_another_task_run() {
        let semaphore = Arc::new(Semaphore::new(2));
        let mut slot = TaskSlot::acquire(Arc::clone(&semaphore), 2).await.unwrap();
        assert_eq!(semaphore.available_permits(), 1);
        slot.release();
        assert_eq!(semaphore.available_permits(), 2);
        assert!(slot.reacquire().await);
        // A held slot isn't taken twice.
        assert!(slot.reacquire().await);
        assert_eq!(semaphore.available_permits(), 1);
        drop(slot);
        assert_eq!(semaphore.available_permits(), 2);
    }

    #[test]
    fn small_archives_let_more_downloads_go_without_a_slot() {
        let downloads = SlotlessDownloads::default();
        let count = || {
            let mut slot = TaskSlot::unlimited();
            std::iter::from_fn(|| downloads.start(&mut slot)).collect::<Vec<_>>().len()
        };
        assert_eq!(count(), 2);
        for (size, expected) in
            [(LARGE_ARCHIVE - 1, 6), (0, 10), (0, 14), (0, 16), (0, 16), (LARGE_ARCHIVE, 2), (0, 6)]
        {
            downloads.finished(size);
            assert_eq!(count(), expected);
        }
    }

    #[tokio::test]
    async fn a_download_over_the_limit_holds_its_slot() {
        let downloads = SlotlessDownloads::default();
        let semaphore = Arc::new(Semaphore::new(MIN_SLOTLESS + 1));
        let mut slots = Vec::new();
        for _ in 0..=MIN_SLOTLESS {
            slots.push(TaskSlot::acquire(Arc::clone(&semaphore), 4).await.unwrap());
        }
        let mut started: Vec<_> = slots.iter_mut().map(|slot| downloads.start(slot)).collect();
        assert_eq!(started.iter().flatten().count(), MIN_SLOTLESS);
        assert_eq!(semaphore.available_permits(), MIN_SLOTLESS);
        started.clear();
        assert!(downloads.start(slots.last_mut().unwrap()).is_some());
        assert_eq!(semaphore.available_permits(), MIN_SLOTLESS + 1);
    }

    #[tokio::test]
    async fn a_limit_of_one_never_lets_two_tasks_overlap() {
        let semaphore = Arc::new(Semaphore::new(1));
        let mut slot = TaskSlot::acquire(Arc::clone(&semaphore), 1).await.unwrap();
        slot.release();
        assert_eq!(semaphore.available_permits(), 0);
        assert!(slot.reacquire().await);
    }

    #[tokio::test]
    async fn no_slot_is_taken_back_once_the_graph_stopped() {
        let semaphore = Arc::new(Semaphore::new(2));
        let mut held = TaskSlot::acquire(Arc::clone(&semaphore), 2).await.unwrap();
        let mut released = TaskSlot::acquire(Arc::clone(&semaphore), 2).await.unwrap();
        released.release();
        semaphore.close();
        assert!(held.reacquire().await);
        assert!(!released.reacquire().await);
        assert!(TaskSlot::acquire(semaphore, 2).await.is_none());
    }

    #[tokio::test]
    async fn an_unlimited_slot_has_nothing_to_give_up() {
        let mut slot = TaskSlot::unlimited();
        slot.release();
        assert!(slot.reacquire().await);
    }
}
