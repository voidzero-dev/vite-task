//! Fetches sent before their tasks are ready, so that a task's lookup finds
//! the response already there instead of waiting a round trip for it.
//!
//! Only the response is fetched ahead. The task's own lookup still decides
//! whether an entry in it is a hit, by checking it against the files as they
//! are once the task is ready, and downloads its archive.

use std::{
    sync::{Mutex, PoisonError},
    time::Duration,
};

use rustc_hash::FxHashMap;
use tokio::{sync::oneshot, time::Instant};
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

type FetchResult = Result<Option<Fetched>, ReadError>;

/// Receives the result of a fetch sent ahead, and when it arrived.
type Receiver = oneshot::Receiver<(Instant, FetchResult)>;

/// The keys that identify a fetch.
#[derive(Debug, PartialEq, Eq, Hash)]
struct Request {
    key: Box<[u8]>,
    secondary_key: Box<[u8]>,
}

/// The fetches from one endpoint that were sent ahead. `None` once the task's
/// lookup claimed a fetch, whether or not it was sent ahead.
#[derive(Debug, Default)]
pub(super) struct Prefetches(Mutex<FxHashMap<Request, Option<Receiver>>>);

/// Hands the response of a fetch sent ahead to the task's lookup.
pub(super) struct Prefetch(oneshot::Sender<(Instant, FetchResult)>);

impl Prefetch {
    pub(super) fn finish(self, fetched: FetchResult) {
        // The lookup may have been cancelled.
        let _ = self.0.send((Instant::now(), fetched));
    }
}

impl Prefetches {
    /// Start a fetch ahead of its task. Returns `None` if it was already
    /// sent, ahead or by the task.
    pub(super) fn start(&self, key: &[u8], secondary_key: &[u8]) -> Option<Prefetch> {
        let request = Request { key: key.into(), secondary_key: secondary_key.into() };
        let mut requests = self.0.lock().unwrap_or_else(PoisonError::into_inner);
        if requests.contains_key(&request) {
            return None;
        }
        let (sender, receiver) = oneshot::channel();
        requests.insert(request, Some(receiver));
        drop(requests);
        Some(Prefetch(sender))
    }

    /// Claim a fetch for the task's lookup, which is about to need it. Returns
    /// what was fetched ahead, or `None` if the lookup has to send the fetch
    /// itself.
    ///
    /// A fetch still in flight is waited for, and its result, even an error,
    /// is the lookup's: the lookup waits no longer than for its own fetch. An
    /// error from before the lookup, or a response older than [`MAX_AGE`],
    /// isn't used, since a new fetch may get another answer.
    pub(super) async fn claim(
        &self,
        key: &[u8],
        secondary_key: &[u8],
        cancel_token: &CancellationToken,
    ) -> Option<FetchResult> {
        let request = Request { key: key.into(), secondary_key: secondary_key.into() };
        let claimed = self.0.lock().unwrap_or_else(PoisonError::into_inner).insert(request, None);
        let mut receiver = claimed.flatten()?;
        match receiver.try_recv() {
            Ok((at, fetched)) => {
                let usable = fetched.is_ok() && at.elapsed() < MAX_AGE;
                tracing::debug!(usable, age = ?at.elapsed(), "fetched ahead from the remote cache");
                usable.then_some(fetched)
            }
            Err(oneshot::error::TryRecvError::Empty) => {
                let Some(result) = cancel_token.run_until_cancelled(receiver).await else {
                    return Some(Err(ReadError::Cancelled));
                };
                result.ok().map(|(_, fetched)| fetched)
            }
            Err(oneshot::error::TryRecvError::Closed) => None,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const KEY: &[u8] = b"key";
    const SECONDARY: &[u8] = b"secondary";

    async fn claim(prefetches: &Prefetches) -> Option<FetchResult> {
        prefetches.claim(KEY, SECONDARY, &CancellationToken::new()).await
    }

    const fn found() -> Fetched {
        Fetched::Exact { entries: Vec::new() }
    }

    #[tokio::test]
    async fn a_response_is_used_once() {
        let prefetches = Prefetches::default();
        prefetches.start(KEY, SECONDARY).unwrap().finish(Ok(Some(found())));
        assert!(matches!(claim(&prefetches).await, Some(Ok(Some(_)))));
        // A second lookup with the same keys asks the server again.
        assert!(claim(&prefetches).await.is_none());
    }

    #[tokio::test]
    async fn only_the_same_keys_get_the_response() {
        let prefetches = Prefetches::default();
        prefetches.start(KEY, SECONDARY).unwrap().finish(Ok(Some(found())));
        let cancel_token = CancellationToken::new();
        assert!(prefetches.claim(KEY, b"other", &cancel_token).await.is_none());
        assert!(prefetches.claim(b"other", SECONDARY, &cancel_token).await.is_none());
        assert!(claim(&prefetches).await.is_some());
    }

    #[tokio::test]
    async fn a_claimed_fetch_is_not_sent_ahead() {
        let prefetches = Prefetches::default();
        assert!(claim(&prefetches).await.is_none());
        assert!(prefetches.start(KEY, SECONDARY).is_none());
    }

    #[tokio::test]
    async fn an_old_response_is_not_used() {
        for (age, usable) in [(MAX_AGE / 2, true), (MAX_AGE, false)] {
            for fetched in [Ok(Some(found())), Ok(None)] {
                let prefetches = Prefetches::default();
                let prefetch = prefetches.start(KEY, SECONDARY).unwrap();
                let at = Instant::now().checked_sub(age).unwrap();
                prefetch.0.send((at, fetched)).unwrap();
                assert_eq!(claim(&prefetches).await.is_some(), usable, "{age:?}");
            }
        }
    }

    #[tokio::test]
    async fn an_error_counts_only_for_a_lookup_that_waited_for_it() {
        let prefetches = Prefetches::default();
        prefetches.start(KEY, SECONDARY).unwrap().finish(Err(ReadError::Unavailable));
        assert!(claim(&prefetches).await.is_none());

        let prefetches = Prefetches::default();
        let prefetch = prefetches.start(KEY, SECONDARY).unwrap();
        // `join!` polls the claim first, so it's waiting when the fetch fails.
        let (claimed, ()) = tokio::join!(claim(&prefetches), async {
            prefetch.finish(Err(ReadError::Unavailable));
        });
        assert!(matches!(claimed, Some(Err(ReadError::Unavailable))), "{claimed:?}");
    }

    #[tokio::test]
    async fn a_dropped_fetch_leaves_the_lookup_to_fetch() {
        let prefetches = Prefetches::default();
        let prefetch = prefetches.start(KEY, SECONDARY).unwrap();
        let (claimed, ()) = tokio::join!(claim(&prefetches), async { drop(prefetch) });
        assert!(claimed.is_none(), "{claimed:?}");
    }

    #[tokio::test]
    async fn cancelling_stops_waiting_for_a_fetch() {
        let prefetches = Prefetches::default();
        let _in_flight = prefetches.start(KEY, SECONDARY).unwrap();
        let cancel_token = CancellationToken::new();
        let (claimed, ()) = tokio::join!(prefetches.claim(KEY, SECONDARY, &cancel_token), async {
            cancel_token.cancel();
        });
        assert!(matches!(claimed, Some(Err(ReadError::Cancelled))), "{claimed:?}");
    }
}
