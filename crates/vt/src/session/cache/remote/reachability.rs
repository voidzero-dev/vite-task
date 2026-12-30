//! Stops waiting for an endpoint that can't be connected to, such as an
//! internal one without the VPN, or one behind a firewall that drops packets.
//! Each connection to it takes the whole connect timeout to fail, so the
//! requests of a run share the outcome instead of each waiting for it.

use std::{
    pin::pin,
    sync::atomic::{AtomicBool, Ordering},
    time::Duration,
};

use tokio::{sync::Notify, time::Instant};
use vt_remote_cache::Error;

use super::retry::{OutageBreaker, OutageOutcome};

/// How long an attempt must have taken to fail to connect for that to count for
/// the whole endpoint. A refused connection fails much sooner, and may succeed
/// on a retry, such as when the server is restarting. This is below the connect
/// timeout because a DNS lookup can give up earlier: after 5 seconds on musl.
const SLOW_CONNECT: Duration = Duration::from_secs(5);

/// When a fetch is sent again on another connection while the first may still
/// be connecting.
const SECOND_FETCH_DELAY: Duration = Duration::from_secs(3);

/// The endpoint couldn't be connected to. The source is why, or `None` for a
/// request that was skipped or stopped because another one found out.
#[derive(Debug, thiserror::Error)]
#[error("remote cache unreachable")]
pub struct Unreachable(#[source] Option<Error>);

/// Whether an endpoint can be connected to. Only a run that hasn't reached it
/// yet gives up on it. After that, a failure to connect is like any other
/// network error: it's retried, and counts toward the outage breakers.
#[derive(Debug)]
pub(super) struct Reachability {
    /// Whether a request got past connecting.
    reached: AtomicBool,
    /// Open while requests are skipped. Later, one request at a time checks
    /// whether the endpoint can be reached now.
    outage: OutageBreaker,
    /// Notified when the endpoint is given up on.
    gave_up: Notify,
    second_fetch_delay: Duration,
}

impl Reachability {
    pub(super) const fn new(cooldown: Duration) -> Self {
        Self {
            reached: AtomicBool::new(false),
            outage: OutageBreaker::new(1, cooldown),
            gave_up: Notify::const_new(),
            second_fetch_delay: SECOND_FETCH_DELAY,
        }
    }

    fn reached(&self) -> bool {
        self.reached.load(Ordering::Relaxed)
    }

    /// Run one attempt of a request, unless the endpoint was given up on. If
    /// it is given up on during the attempt, the attempt is dropped.
    pub(super) async fn attempt<T>(
        &self,
        request: impl Future<Output = Result<T, Error>>,
    ) -> Result<Result<T, Error>, Unreachable> {
        if self.reached() {
            return Ok(request.await);
        }
        // Created before checking the breaker, so no notification is missed.
        let gave_up = self.gave_up.notified();
        let Some(permit) = self.outage.enter() else {
            return Err(Unreachable(None));
        };
        let start = Instant::now();
        let result = tokio::select! {
            biased;
            result = request => result,
            () = gave_up => return Err(Unreachable(None)),
        };
        match result {
            Err(err) if err.is_connect() => {
                if self.reached() || start.elapsed() < SLOW_CONNECT {
                    permit.finish(OutageOutcome::Healthy);
                    return Ok(Err(err));
                }
                permit.finish(OutageOutcome::Outage);
                self.gave_up.notify_waiters();
                Err(Unreachable(Some(err)))
            }
            // Nothing was sent to the endpoint.
            Err(err) if err.retry_hint() == vt_remote_cache::RetryHint::Local => Ok(Err(err)),
            result => {
                self.reached.store(true, Ordering::Relaxed);
                permit.finish(OutageOutcome::Healthy);
                Ok(result)
            }
        }
    }

    /// Send a fetch, and until the endpoint has been reached, send it again
    /// on another connection if there is no response soon. A single connection
    /// can fail while others work, such as when its packets are lost or a load
    /// balancer sends it to a dead server, and it alone shouldn't decide that
    /// the endpoint is unreachable.
    pub(super) async fn fetch<T, F>(&self, send: impl Fn() -> F) -> Result<T, Error>
    where
        F: Future<Output = Result<T, Error>>,
    {
        let mut first = pin!(send());
        if self.reached() {
            return first.await;
        }
        if let Ok(result) = tokio::time::timeout(self.second_fetch_delay, &mut first).await {
            return result;
        }
        if self.reached() {
            return first.await;
        }
        tokio::select! {
            result = &mut first => result,
            Ok(fetched) = send() => Ok(fetched),
        }
    }
}

#[cfg(test)]
mod tests {
    use std::{future::ready, net::TcpListener, sync::Arc};

    use vt_remote_cache::{Client, HeaderMap, TlsConfig, auth::Anonymous};

    use super::*;

    const COOLDOWN: Duration = Duration::from_secs(30);

    fn client(url: &str) -> Client {
        Client::new(url, Arc::new(Anonymous), HeaderMap::new(), &TlsConfig::default()).unwrap()
    }

    /// An endpoint that never finishes connecting: nothing answers the TLS
    /// handshake. With a paused clock, connecting times out at once.
    fn silent() -> (TcpListener, Client) {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let client = client(&vt_str::format!("https://{}", listener.local_addr().unwrap()));
        (listener, client)
    }

    fn assert_unreachable<T: std::fmt::Debug>(
        result: &Result<Result<T, Error>, Unreachable>,
        found_out: bool,
    ) {
        let Err(Unreachable(source)) = result else { panic!("{result:?}") };
        assert_eq!(source.is_some(), found_out, "{result:?}");
    }

    #[tokio::test(start_paused = true)]
    async fn the_first_connect_timeout_decides_for_every_request() {
        let (_listener, client) = silent();
        let reachability = Reachability::new(COOLDOWN);
        let (first, later) = tokio::join!(
            reachability.attempt(reachability.fetch(|| client.fetch(b"k", b"s"))),
            async {
                // Starts while the first is connecting, and so would time out later.
                tokio::time::advance(Duration::from_secs(1)).await;
                reachability.attempt(client.store(b"k", b"s", b"v", None)).await
            },
        );
        assert_unreachable(&first, true);
        assert_unreachable(&later, false);
        assert_unreachable(&reachability.attempt(ready(Ok(()))).await, false);
    }

    #[tokio::test(start_paused = true)]
    async fn an_endpoint_that_was_reached_is_not_given_up_on() {
        let (_listener, client) = silent();
        for reached_with in [
            Ok(()),
            Err(Error::Status {
                status: vt_remote_cache::StatusCode::SERVICE_UNAVAILABLE,
                message: None,
                retry_after: None,
            }),
        ] {
            let reachability = Reachability::new(COOLDOWN);
            reachability.attempt(ready(reached_with)).await.unwrap().ok();
            for _ in 0..3 {
                let err =
                    reachability.attempt(client.fetch(b"k", b"s")).await.unwrap().unwrap_err();
                assert!(err.is_connect(), "{err:?}");
            }
        }
    }

    #[tokio::test(start_paused = true)]
    async fn an_endpoint_reached_during_the_attempt_is_not_given_up_on() {
        let (_listener, client) = silent();
        let reachability = Reachability::new(COOLDOWN);
        let (stuck, fetched) =
            tokio::join!(reachability.attempt(client.fetch(b"k", b"s")), async {
                tokio::time::advance(Duration::from_secs(1)).await;
                reachability.attempt(ready(Ok(()))).await
            });
        assert!(stuck.unwrap().unwrap_err().is_connect());
        fetched.unwrap().unwrap();
    }

    #[tokio::test(start_paused = true)]
    async fn an_endpoint_is_tried_again_after_the_cooldown() {
        let (_listener, client) = silent();
        let reachability = Reachability::new(COOLDOWN);
        assert_unreachable(&reachability.attempt(client.fetch(b"k", b"s")).await, true);

        // Still unreachable: one request finds out, and the others are skipped.
        tokio::time::advance(COOLDOWN).await;
        let (probe, skipped) = tokio::join!(
            reachability.attempt(client.fetch(b"k", b"s")),
            reachability.attempt(ready(Ok(()))),
        );
        assert_unreachable(&probe, true);
        assert_unreachable(&skipped, false);

        // Reachable again.
        tokio::time::advance(COOLDOWN).await;
        for _ in 0..3 {
            reachability.attempt(ready(Ok(()))).await.unwrap().unwrap();
        }
    }

    #[tokio::test]
    async fn a_refused_connection_is_not_given_up_on() {
        // Nothing can listen on port 0.
        let client = client("http://127.0.0.1:0");
        let reachability = Reachability::new(COOLDOWN);
        for _ in 0..4 {
            let err = reachability.attempt(client.fetch(b"k", b"s")).await.unwrap().unwrap_err();
            assert!(err.is_connect(), "{err:?}");
        }
    }

    #[tokio::test]
    async fn a_fetch_succeeds_on_a_second_connection_when_the_first_is_stuck() {
        let (_listener, stuck) = silent();
        let reachability =
            Reachability { second_fetch_delay: Duration::ZERO, ..Reachability::new(COOLDOWN) };
        let sent = std::cell::Cell::new(0);
        let fetch = || {
            sent.set(sent.get() + 1);
            let is_first = sent.get() == 1;
            let stuck = &stuck;
            async move { if is_first { stuck.fetch(b"k", b"s").await } else { Ok(None) } }
        };
        let fetched = reachability.attempt(reachability.fetch(fetch)).await;
        assert!(matches!(fetched, Ok(Ok(None))), "{fetched:?}");
        assert_eq!(sent.get(), 2);

        // Once the endpoint has been reached, a fetch is sent once.
        sent.set(1);
        reachability.attempt(reachability.fetch(fetch)).await.unwrap().unwrap();
        assert_eq!(sent.get(), 2);
    }
}
