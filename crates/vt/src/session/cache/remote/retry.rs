//! Retries failed remote cache operations, and pauses them while the endpoint
//! is in trouble.

use std::{
    fmt::Debug,
    sync::{Mutex, PoisonError},
    time::Duration,
};

use tokio::time::Instant;
use vt_remote_cache::RetryHint;

/// How long operations are skipped after one failed because the endpoint is in
/// trouble, so that not every task waits for it.
const PAUSE: Duration = Duration::from_secs(30);

/// How often and for how long one kind of operation is retried.
#[derive(Debug, Clone, Copy)]
pub(super) struct RetryPolicy {
    /// Number of retries after the first attempt.
    pub max_retries: u32,
    /// Delay before the first retry; doubles on each subsequent retry.
    pub base_delay: Duration,
    /// No retry starts later than this after the operation started. An attempt
    /// that is already running isn't stopped.
    pub max_elapsed: Duration,
}

impl RetryPolicy {
    /// For fetches and downloads, which tasks wait for.
    pub const READ: Self = Self {
        max_retries: 2,
        base_delay: Duration::from_millis(250),
        max_elapsed: Duration::from_secs(15),
    };
    /// For uploads, which run in the background.
    pub const UPLOAD: Self = Self {
        max_retries: 3,
        base_delay: Duration::from_millis(500),
        max_elapsed: Duration::from_secs(60),
    };

    /// The delay after the failed attempt number `attempt`, counted from 0. Up
    /// to half of it is taken off at random, so that operations that failed
    /// together don't retry together.
    fn delay(self, attempt: u32) -> Duration {
        let random = f64::from(getrandom::u32().unwrap_or(0)) / f64::from(u32::MAX);
        (self.base_delay * 2_u32.pow(attempt)).mul_f64(random.mul_add(-0.5, 1.0))
    }
}

/// The error of an operation that [`Operations::run`] runs.
pub(super) trait OperationError: Debug {
    /// What to do after this error.
    fn retry_hint(&self) -> RetryHint;
    /// The error of an operation that is skipped during a pause.
    fn unavailable() -> Self;
}

/// The operations of one kind, reads or uploads, on an endpoint.
#[derive(Debug)]
pub(super) struct Operations {
    policy: RetryPolicy,
    paused_until: Mutex<Option<Instant>>,
}

impl Operations {
    pub const fn new(policy: RetryPolicy) -> Self {
        Self { policy, paused_until: Mutex::new(None) }
    }

    /// Run `attempt` until it succeeds or shouldn't be retried any more. If
    /// the endpoint is in trouble then, operations that start in the next
    /// [`PAUSE`] are skipped. Those already running go on, and their success
    /// doesn't end the pause.
    pub async fn run<T, E: OperationError, F: Future<Output = Result<T, E>>>(
        &self,
        operation: &'static str,
        attempt: impl Fn() -> F,
    ) -> Result<T, E> {
        let started = Instant::now();
        if self.paused_until().is_some_and(|until| started < until) {
            tracing::debug!(operation, "skipping a remote cache operation during a pause");
            return Err(E::unavailable());
        }
        let mut retries = 0;
        loop {
            let error = match attempt().await {
                Ok(value) => return Ok(value),
                Err(error) => error,
            };
            let hint = error.retry_hint();
            if hint == RetryHint::GiveUp {
                return Err(error);
            }
            let delay = self.policy.delay(retries);
            if hint == RetryHint::Pause
                || retries == self.policy.max_retries
                || started.elapsed() + delay >= self.policy.max_elapsed
            {
                tracing::debug!(operation, retries, ?error, "pausing remote cache operations");
                *self.paused_until() = Some(Instant::now() + PAUSE);
                return Err(error);
            }
            tracing::debug!(operation, retries, ?delay, ?error, "retrying");
            sleep(delay).await;
            retries += 1;
        }
    }

    fn paused_until(&self) -> std::sync::MutexGuard<'_, Option<Instant>> {
        self.paused_until.lock().unwrap_or_else(PoisonError::into_inner)
    }
}

#[expect(
    clippy::disallowed_methods,
    reason = "intentional backoff delay between remote cache retry attempts"
)]
async fn sleep(duration: Duration) {
    if !duration.is_zero() {
        tokio::time::sleep(duration).await;
    }
}

#[cfg(test)]
mod tests {
    use std::cell::Cell;

    use super::*;

    #[derive(Debug, PartialEq, Eq)]
    enum TestError {
        Failed(RetryHint),
        Skipped,
    }

    impl OperationError for TestError {
        fn retry_hint(&self) -> RetryHint {
            match self {
                Self::Failed(hint) => *hint,
                Self::Skipped => RetryHint::GiveUp,
            }
        }

        fn unavailable() -> Self {
            Self::Skipped
        }
    }

    /// Run an operation whose attempts each take `duration` and fail with
    /// `hint`. Returns its error, its number of attempts and how long it took.
    async fn fail(
        operations: &Operations,
        hint: RetryHint,
        duration: Duration,
    ) -> (TestError, u32, Duration) {
        let attempts = Cell::new(0);
        let started = Instant::now();
        let error = operations
            .run("test", || async {
                attempts.set(attempts.get() + 1);
                sleep(duration).await;
                Err::<(), _>(TestError::Failed(hint))
            })
            .await
            .unwrap_err();
        (error, attempts.get(), started.elapsed())
    }

    #[test]
    fn delays_double_and_lose_up_to_half_at_random() {
        for (attempt, nominal) in [(0, 500), (1, 1000), (2, 2000)] {
            let nominal = Duration::from_millis(nominal);
            for _ in 0..64 {
                let delay = RetryPolicy::UPLOAD.delay(attempt);
                assert!(delay >= nominal / 2 && delay <= nominal, "{delay:?}");
            }
        }
    }

    #[tokio::test(start_paused = true)]
    async fn operation_that_fails_after_its_retries_starts_a_pause() {
        let operations = Operations::new(RetryPolicy::READ);
        let (error, attempts, _) = fail(&operations, RetryHint::Retry, Duration::ZERO).await;
        assert_eq!((error, attempts), (TestError::Failed(RetryHint::Retry), 3));

        let skipped = async || operations.run("test", || async { Ok(()) }).await;
        assert_eq!(skipped().await, Err(TestError::Skipped));
        tokio::time::advance(PAUSE.checked_sub(Duration::from_secs(1)).unwrap()).await;
        assert_eq!(skipped().await, Err(TestError::Skipped));
        tokio::time::advance(Duration::from_secs(1)).await;
        assert_eq!(skipped().await, Ok(()));
    }

    /// On an endpoint that answers nothing, a fetch fails after 10 seconds.
    #[tokio::test(start_paused = true)]
    async fn no_retry_starts_after_the_time_limit() {
        let operations = Operations::new(RetryPolicy::READ);
        let (_, attempts, elapsed) =
            fail(&operations, RetryHint::Retry, Duration::from_secs(10)).await;
        assert_eq!(attempts, 2);
        assert!(elapsed < Duration::from_secs(21), "{elapsed:?}");
    }

    #[tokio::test(start_paused = true)]
    async fn rate_limit_starts_a_pause_without_a_retry() {
        let operations = Operations::new(RetryPolicy::READ);
        let (_, attempts, _) = fail(&operations, RetryHint::Pause, Duration::ZERO).await;
        assert_eq!(attempts, 1);
        let (error, attempts, _) = fail(&operations, RetryHint::Pause, Duration::ZERO).await;
        assert_eq!((error, attempts), (TestError::Skipped, 0));
    }

    #[tokio::test(start_paused = true)]
    async fn other_errors_are_not_retried_and_start_no_pause() {
        let operations = Operations::new(RetryPolicy::READ);
        for _ in 0..4 {
            let (error, attempts, _) = fail(&operations, RetryHint::GiveUp, Duration::ZERO).await;
            assert_eq!((error, attempts), (TestError::Failed(RetryHint::GiveUp), 1));
        }
    }

    #[tokio::test(start_paused = true)]
    async fn operation_that_was_running_finishes_and_does_not_end_the_pause() {
        let operations = Operations::new(RetryPolicy::READ);
        let running = operations.run("test", || async {
            sleep(Duration::from_secs(1)).await;
            Ok::<_, TestError>(())
        });
        let (finished, _) =
            tokio::join!(running, fail(&operations, RetryHint::Pause, Duration::ZERO));
        assert_eq!(finished, Ok(()));
        let (error, ..) = fail(&operations, RetryHint::Pause, Duration::ZERO).await;
        assert_eq!(error, TestError::Skipped);
    }
}
