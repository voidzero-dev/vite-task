//! A task's place among the tasks that run at once.

use std::sync::Arc;

use tokio::sync::{OwnedSemaphorePermit, Semaphore};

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
