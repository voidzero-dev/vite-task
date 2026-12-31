//! Fetches sent before their tasks are ready, so that a task's lookup finds
//! the response already there instead of waiting a round trip for it.
//!
//! Only the response is fetched ahead. The task's own lookup still decides
//! whether an entry in it is a hit, by checking it against the files as they
//! are once the task is ready, and downloads its archive.

use std::{
    sync::{
        Arc, Mutex, PoisonError,
        atomic::{AtomicUsize, Ordering},
    },
    time::Duration,
};

use rustc_hash::FxHashMap;
use tokio::{
    sync::{Semaphore, SemaphorePermit, oneshot},
    time::Instant,
};
use tokio_util::sync::CancellationToken;
use vt_remote_cache::Fetched;

use super::ReadError;

/// How long a response stands in for a fetch that the task would send itself.
///
/// While a task waits for its dependencies, another machine can store a result
/// for it, or the server can remove the one it had. For a task that waited
/// longer than this, one more round trip hardly matters, and running a task
/// that has a result does.
const MAX_AGE: Duration = Duration::from_secs(10);

/// The most fetches that can be ahead of their tasks: sent, but not used yet.
const MAX_AHEAD: usize = 16;

type FetchResult = Result<Option<Fetched>, ReadError>;

/// How many more fetches can be ahead of their tasks each time a task used one.
const GROWTH: usize = 4;

/// Limits how many fetches are ahead of their tasks. It starts with one, and
/// allows [`GROWTH`] more for each that a task used, up to [`MAX_AHEAD`]. So a
/// run that stops early, whose server fails, or whose tasks take long wastes
/// few.
#[derive(Debug)]
pub(super) struct Window {
    /// A permit for each fetch that can be sent now. Closed once no more
    /// fetches are to be sent ahead in this run.
    permits: Semaphore,
    size: AtomicUsize,
}

impl Default for Window {
    fn default() -> Self {
        Self { permits: Semaphore::new(1), size: AtomicUsize::new(1) }
    }
}

impl Window {
    /// Wait until another fetch can be sent ahead. The permit counts until
    /// [`Prefetches::claim`] frees it, or is returned by dropping it if
    /// nothing is sent. Returns `None` once the prefetching has ended.
    pub(super) async fn acquire(&self) -> Option<SemaphorePermit<'_>> {
        self.permits.acquire().await.ok()
    }

    fn used(&self) {
        let grown = |size: usize| (size + GROWTH).min(MAX_AHEAD);
        let size = self.size.update(Ordering::Relaxed, Ordering::Relaxed, grown);
        // The one that was used, and those that the window grew by.
        self.permits.add_permits(1 + grown(size) - size);
    }

    /// Send no more fetches ahead.
    pub(super) fn end(&self) {
        self.permits.close();
    }
}

/// Receives the result of a fetch sent ahead, and when it arrived.
type Receiver = oneshot::Receiver<(Instant, FetchResult)>;

/// The keys that identify a fetch.
#[derive(Debug, PartialEq, Eq, Hash)]
struct Request {
    key: Box<[u8]>,
    secondary_key: Box<[u8]>,
}

/// A fetch that was sent ahead.
#[derive(Debug)]
struct Sent {
    at: Instant,
    receiver: Receiver,
}

/// The fetches from one endpoint that were sent ahead. `None` once the task's
/// lookup claimed a fetch, whether or not it was sent ahead.
#[derive(Debug)]
pub(super) struct Prefetches {
    requests: Mutex<FxHashMap<Request, Option<Sent>>>,
    window: Arc<Window>,
}

/// Hands the result of a fetch sent ahead to the task's lookup.
pub(super) struct Prefetch(oneshot::Sender<(Instant, FetchResult)>);

impl Prefetch {
    pub(super) fn finish(self, fetched: FetchResult) {
        // The lookup may have been cancelled.
        let _ = self.0.send((Instant::now(), fetched));
    }
}

/// What a lookup claimed.
#[derive(Debug)]
pub(super) enum Claimed {
    /// Nothing usable was fetched ahead: the lookup sends the fetch itself.
    Nothing,
    /// The fetch is done.
    Fetched(FetchResult),
    /// The fetch sent ahead failed while the lookup waited for it. It counts
    /// as the first attempt of the lookup, which started `elapsed` ago.
    FirstAttemptFailed { elapsed: Duration, error: ReadError },
}

impl Prefetches {
    pub(super) fn new(window: Arc<Window>) -> Self {
        Self { requests: Mutex::default(), window }
    }

    /// Start a fetch ahead of its task. Returns `None` if it was already
    /// sent, ahead or by the task.
    pub(super) fn start(&self, key: &[u8], secondary_key: &[u8]) -> Option<Prefetch> {
        let request = Request { key: key.into(), secondary_key: secondary_key.into() };
        let mut requests = self.requests.lock().unwrap_or_else(PoisonError::into_inner);
        if requests.contains_key(&request) {
            return None;
        }
        let (sender, receiver) = oneshot::channel();
        requests.insert(request, Some(Sent { at: Instant::now(), receiver }));
        drop(requests);
        Some(Prefetch(sender))
    }

    /// Claim a fetch for the task's lookup, which is about to need it.
    ///
    /// A fetch still in flight is waited for, so the lookup never waits longer
    /// than for its own fetch. An error from before the lookup, or a response
    /// older than [`MAX_AGE`], isn't used, since a new fetch may get another
    /// answer. An old response also ends the prefetching, since the tasks take
    /// too long for it to pay off.
    pub(super) async fn claim(
        &self,
        key: &[u8],
        secondary_key: &[u8],
        cancel_token: &CancellationToken,
    ) -> Claimed {
        let request = Request { key: key.into(), secondary_key: secondary_key.into() };
        let claimed =
            self.requests.lock().unwrap_or_else(PoisonError::into_inner).insert(request, None);
        let Some(Sent { at: sent_at, mut receiver }) = claimed.flatten() else {
            return Claimed::Nothing;
        };
        match receiver.try_recv() {
            Ok((at, fetched)) => {
                let is_fresh = at.elapsed() < MAX_AGE;
                tracing::debug!(
                    ok = fetched.is_ok(),
                    age = ?at.elapsed(),
                    "fetched ahead from the remote cache"
                );
                if is_fresh {
                    self.window.used();
                } else {
                    self.window.end();
                }
                if is_fresh && fetched.is_ok() {
                    Claimed::Fetched(fetched)
                } else {
                    Claimed::Nothing
                }
            }
            Err(oneshot::error::TryRecvError::Empty) => {
                self.window.used();
                let Some(result) = cancel_token.run_until_cancelled(receiver).await else {
                    return Claimed::Fetched(Err(ReadError::Cancelled));
                };
                match result {
                    Ok((_, Err(error))) => {
                        Claimed::FirstAttemptFailed { elapsed: sent_at.elapsed(), error }
                    }
                    Ok((_, fetched)) => Claimed::Fetched(fetched),
                    Err(_) => Claimed::Nothing,
                }
            }
            Err(oneshot::error::TryRecvError::Closed) => Claimed::Nothing,
        }
    }
}

#[cfg(test)]
mod tests {
    use vt_remote_cache::Error;

    use super::*;

    const KEY: &[u8] = b"key";
    const SECONDARY: &[u8] = b"secondary";

    fn prefetches() -> Prefetches {
        Prefetches::new(Arc::default())
    }

    async fn claim(prefetches: &Prefetches) -> Claimed {
        prefetches.claim(KEY, SECONDARY, &CancellationToken::new()).await
    }

    /// Send a fetch ahead, as [`super::super::RemoteClients::prefetch`] does.
    async fn send(prefetches: &Prefetches, key: &[u8]) -> Prefetch {
        prefetches.window.acquire().await.unwrap().forget();
        prefetches.start(key, SECONDARY).unwrap()
    }

    const fn found() -> Fetched {
        Fetched::Exact { entries: Vec::new() }
    }

    #[tokio::test]
    async fn a_response_is_used_once() {
        let prefetches = prefetches();
        send(&prefetches, KEY).await.finish(Ok(Some(found())));
        assert!(matches!(claim(&prefetches).await, Claimed::Fetched(Ok(Some(_)))));
        // A second lookup with the same keys asks the server again.
        assert!(matches!(claim(&prefetches).await, Claimed::Nothing));
    }

    #[tokio::test]
    async fn only_the_same_keys_get_the_response() {
        let prefetches = prefetches();
        send(&prefetches, KEY).await.finish(Ok(Some(found())));
        let cancel_token = CancellationToken::new();
        for (key, secondary_key) in [(KEY, b"other".as_slice()), (b"other", SECONDARY)] {
            let claimed = prefetches.claim(key, secondary_key, &cancel_token).await;
            assert!(matches!(claimed, Claimed::Nothing), "{claimed:?}");
        }
        assert!(matches!(claim(&prefetches).await, Claimed::Fetched(_)));
    }

    #[tokio::test]
    async fn a_claimed_fetch_is_not_sent_ahead() {
        let prefetches = prefetches();
        assert!(matches!(claim(&prefetches).await, Claimed::Nothing));
        assert!(prefetches.start(KEY, SECONDARY).is_none());
    }

    #[tokio::test]
    async fn an_old_response_is_not_used_and_ends_the_prefetching() {
        for (age, usable) in [(MAX_AGE / 2, true), (MAX_AGE, false)] {
            for fetched in [Ok(Some(found())), Ok(None)] {
                let prefetches = prefetches();
                let prefetch = send(&prefetches, KEY).await;
                let at = Instant::now().checked_sub(age).unwrap();
                prefetch.0.send((at, fetched)).unwrap();
                let claimed = claim(&prefetches).await;
                assert_eq!(matches!(claimed, Claimed::Fetched(_)), usable, "{claimed:?}");
                assert_eq!(prefetches.window.acquire().await.is_some(), usable);
            }
        }
    }

    #[tokio::test]
    async fn an_error_counts_only_for_a_lookup_that_waited_for_it() {
        let prefetches = prefetches();
        send(&prefetches, KEY).await.finish(Err(ReadError::Fetch(Error::InvalidEndpoint(None))));
        assert!(matches!(claim(&prefetches).await, Claimed::Nothing));

        let prefetches = self::prefetches();
        let prefetch = send(&prefetches, KEY).await;
        // `join!` polls the claim first, so it's waiting when the fetch fails.
        let (claimed, ()) = tokio::join!(claim(&prefetches), async {
            prefetch.finish(Err(ReadError::Fetch(Error::InvalidEndpoint(None))));
        });
        assert!(matches!(claimed, Claimed::FirstAttemptFailed { .. }), "{claimed:?}");
    }

    #[tokio::test]
    async fn a_dropped_fetch_leaves_the_lookup_to_fetch() {
        let prefetches = prefetches();
        let prefetch = send(&prefetches, KEY).await;
        let (claimed, ()) = tokio::join!(claim(&prefetches), async { drop(prefetch) });
        assert!(matches!(claimed, Claimed::Nothing), "{claimed:?}");
    }

    #[tokio::test]
    async fn cancelling_stops_waiting_for_a_fetch() {
        let prefetches = prefetches();
        let _in_flight = send(&prefetches, KEY).await;
        let cancel_token = CancellationToken::new();
        let (claimed, ()) = tokio::join!(prefetches.claim(KEY, SECONDARY, &cancel_token), async {
            cancel_token.cancel();
        });
        assert!(matches!(claimed, Claimed::Fetched(Err(ReadError::Cancelled))), "{claimed:?}");
    }

    #[tokio::test]
    async fn more_fetches_are_sent_ahead_as_tasks_use_them() {
        let prefetches = prefetches();
        let available = || prefetches.window.permits.available_permits();
        assert_eq!(available(), 1);
        for (index, size) in [5, 9, 13, 16, 16, 16].into_iter().enumerate() {
            let key = index.to_ne_bytes();
            send(&prefetches, &key).await.finish(Ok(None));
            prefetches.claim(&key, SECONDARY, &CancellationToken::new()).await;
            assert_eq!(available(), size);
        }
    }
}
