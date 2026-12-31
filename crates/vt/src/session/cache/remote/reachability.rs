//! Stops waiting for an endpoint that can't be connected to, such as an
//! internal one without the VPN, or one behind a firewall that drops packets.
//! Each connection to it takes the whole connect timeout to fail, so the
//! requests of a run share the outcome instead of each waiting for it.

use std::{
    pin::pin,
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    },
    time::Duration,
};

use futures_util::{StreamExt as _, stream::FuturesUnordered};
use tokio::{sync::Notify, time::Instant};
use vt_remote_cache::Error;

use super::retry::{OutageBreaker, OutageOutcome, sleep};

/// How long a request must have taken to fail to connect for that to count for
/// the whole endpoint. A refused connection fails much sooner, and may succeed
/// on a retry, such as when the server is restarting. This is below the connect
/// timeout because a DNS lookup can give up earlier: after 5 seconds on musl.
const SLOW_CONNECT: Duration = Duration::from_secs(5);

/// How long a fetch waits for a connection before it tries another one too.
const EXTRA_CONNECTION_DELAY: Duration = Duration::from_secs(1);

/// How many other connections a fetch tries. If DNS doesn't answer, the lookup
/// for the last one can delay the exit of `vp run`, so they stop early.
const MAX_EXTRA_CONNECTIONS: usize = 3;

/// The endpoint couldn't be connected to. The source is why, or `None` for a
/// request that was skipped or stopped because another one found out.
#[derive(Debug, thiserror::Error)]
#[error("remote cache unreachable")]
pub struct Unreachable(#[source] Option<Error>);

/// Whether an endpoint can be connected to. Only a run that hasn't connected to
/// it yet gives up on it. After that, a failure to connect is like any other
/// network error: it's retried, and counts toward the outage breakers.
#[derive(Debug)]
pub(super) struct Reachability {
    /// Set by the client once a connection is established.
    connected: Arc<AtomicBool>,
    /// Open while requests are skipped. Later, one request at a time checks
    /// whether the endpoint can be connected to now.
    outage: OutageBreaker,
    /// Notified when the endpoint is given up on.
    gave_up: Notify,
}

impl Reachability {
    pub(super) const fn new(connected: Arc<AtomicBool>, cooldown: Duration) -> Self {
        Self { connected, outage: OutageBreaker::new(1, cooldown), gave_up: Notify::const_new() }
    }

    fn connected(&self) -> bool {
        self.connected.load(Ordering::Relaxed)
    }

    /// Fail if a request would be skipped now, before preparing one.
    pub(super) fn check(&self) -> Result<(), Unreachable> {
        if !self.connected() && self.outage.is_open() { Err(Unreachable(None)) } else { Ok(()) }
    }

    /// Send a request, unless the endpoint was given up on. If it is given up
    /// on before there is a connection, the request is dropped. `request` must
    /// start with connecting, since the time until that fails is measured.
    pub(super) async fn attempt<T>(
        &self,
        request: impl Future<Output = Result<T, Error>>,
    ) -> Result<Result<T, Error>, Unreachable> {
        if self.connected() {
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
            Err(err)
                if err.is_connect() && start.elapsed() >= SLOW_CONNECT && !self.connected() =>
            {
                permit.finish(OutageOutcome::Outage);
                self.gave_up.notify_waiters();
                Err(Unreachable(Some(err)))
            }
            result => {
                permit.finish(OutageOutcome::Healthy);
                Ok(result)
            }
        }
    }

    /// Send a fetch, and until there is a connection, send it again a few times
    /// on other connections. A single connection can fail while others work,
    /// such as when its packets are lost or a load balancer sends it to a dead
    /// server, and it alone shouldn't decide that the endpoint is unreachable.
    pub(super) async fn fetch<T, F>(&self, send: impl Fn() -> F) -> Result<T, Error>
    where
        F: Future<Output = Result<T, Error>>,
    {
        let mut first = pin!(send());
        let mut others = FuturesUnordered::<F>::new();
        loop {
            // If several are ready, an answer counts more than a failure to
            // connect.
            tokio::select! {
                biased;
                Some(result) = others.next() => {
                    if !matches!(&result, Err(err) if err.is_connect()) {
                        return result;
                    }
                }
                result = &mut first => return result,
                () = sleep(EXTRA_CONNECTION_DELAY), if !self.connected() => {
                    // There may be a connection by now.
                    if others.len() < MAX_EXTRA_CONNECTIONS && !self.connected() {
                        others.push(send());
                    }
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use std::{
        cell::Cell,
        fmt::Debug,
        future::{pending, ready},
        net::TcpListener,
        task::Poll,
    };

    use vt_remote_cache::{Client, HeaderMap, StatusCode, TlsConfig, auth::Anonymous};

    use super::*;

    const COOLDOWN: Duration = Duration::from_secs(30);

    fn client(url: &str) -> Client {
        Client::new(url, Arc::new(Anonymous), HeaderMap::new(), &TlsConfig::default()).unwrap()
    }

    fn reachability(client: &Client) -> Reachability {
        Reachability::new(Arc::clone(client.connected()), COOLDOWN)
    }

    /// An endpoint that never finishes connecting: nothing answers the TLS
    /// handshake. With a paused clock, connecting times out at once.
    fn silent() -> (TcpListener, Client) {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let client = client(&vt_str::format!("https://{}", listener.local_addr().unwrap()));
        (listener, client)
    }

    /// Do what the client does when a connection is established.
    fn connect(client: &Client) {
        client.connected().store(true, Ordering::Relaxed);
    }

    const fn unavailable() -> Error {
        Error::Status { status: StatusCode::SERVICE_UNAVAILABLE, message: None, retry_after: None }
    }

    fn assert_unreachable<T: Debug>(
        result: &Result<Result<T, Error>, Unreachable>,
        found_out: bool,
    ) {
        let Err(Unreachable(source)) = result else { panic!("{result:?}") };
        assert_eq!(source.is_some(), found_out, "{result:?}");
    }

    #[tokio::test(start_paused = true)]
    async fn the_first_connect_timeout_decides_for_every_request() {
        let (_listener, client) = silent();
        let reachability = reachability(&client);
        let (first, later) = tokio::join!(
            reachability.attempt(reachability.fetch(|| client.fetch(b"k", b"s"))),
            async {
                // Starts while the first is connecting, and so would time out later.
                tokio::time::advance(Duration::from_secs(1)).await;
                reachability.attempt(client.fetch(b"k", b"s")).await
            },
        );
        assert_unreachable(&first, true);
        assert_unreachable(&later, false);
        reachability.check().unwrap_err();
        assert_unreachable(&reachability.attempt(ready(Ok(()))).await, false);
    }

    #[tokio::test(start_paused = true)]
    async fn an_endpoint_with_a_connection_is_not_given_up_on() {
        let (_listener, client) = silent();
        let reachability = reachability(&client);
        connect(&client);
        let answered = reachability.attempt(ready(Err::<(), _>(unavailable()))).await;
        assert!(matches!(answered, Ok(Err(Error::Status { .. }))), "{answered:?}");
        for _ in 0..3 {
            let err = reachability.attempt(client.fetch(b"k", b"s")).await.unwrap().unwrap_err();
            assert!(err.is_connect(), "{err:?}");
        }
        reachability.check().unwrap();
    }

    /// Another request's connect timeout doesn't stop a request that is
    /// connected and waits for its response, or sends an upload.
    #[tokio::test(start_paused = true)]
    async fn a_connected_request_is_not_dropped() {
        let (_listener, client) = silent();
        let reachability = reachability(&client);
        let timed_out = Notify::new();
        let (stuck, connected) = tokio::join!(
            async {
                let stuck = reachability.attempt(client.fetch(b"k", b"s")).await;
                timed_out.notify_one();
                stuck
            },
            reachability.attempt(async {
                connect(&client);
                timed_out.notified().await;
                Ok(())
            }),
        );
        assert!(stuck.unwrap().unwrap_err().is_connect());
        connected.unwrap().unwrap();
    }

    #[tokio::test(start_paused = true)]
    async fn an_endpoint_is_tried_again_after_the_cooldown() {
        let (_listener, client) = silent();
        let reachability = reachability(&client);
        assert_unreachable(&reachability.attempt(client.fetch(b"k", b"s")).await, true);

        // Still unreachable: one request finds out, and the others are skipped.
        tokio::time::advance(COOLDOWN).await;
        reachability.check().unwrap();
        let (probe, skipped) = tokio::join!(
            reachability.attempt(client.fetch(b"k", b"s")),
            reachability.attempt(ready(Ok(()))),
        );
        assert_unreachable(&probe, true);
        assert_unreachable(&skipped, false);

        // Reachable again: the others are sent as soon as the first connects,
        // however long it takes from there.
        tokio::time::advance(COOLDOWN).await;
        let probe = reachability.attempt(async {
            connect(&client);
            pending::<Result<(), Error>>().await
        });
        let mut probe = pin!(probe);
        assert!(futures_util::poll!(&mut probe).is_pending());
        reachability.check().unwrap();
        reachability.attempt(ready(Ok(()))).await.unwrap().unwrap();
    }

    #[tokio::test]
    async fn a_refused_connection_is_not_given_up_on() {
        // Nothing can listen on port 0.
        let client = client("http://127.0.0.1:0");
        let reachability = reachability(&client);
        for _ in 0..4 {
            let err = reachability.attempt(client.fetch(b"k", b"s")).await.unwrap().unwrap_err();
            assert!(err.is_connect(), "{err:?}");
        }
    }

    /// A fetch whose first request can't connect takes any answer that another
    /// one gets, even an error, since it shows that the endpoint is reachable.
    #[tokio::test(start_paused = true)]
    async fn a_fetch_takes_the_answer_of_another_connection() {
        for (response, answered) in [(Ok as fn(_) -> _, true), (|_| Err(unavailable()), false)] {
            let (_listener, client) = silent();
            let reachability = reachability(&client);
            let count = Cell::new(0);
            let send = || {
                count.set(count.get() + 1);
                let (is_first, client) = (count.get() == 1, &client);
                async move {
                    if is_first {
                        client.fetch(b"k", b"s").await
                    } else {
                        connect(client);
                        response(None)
                    }
                }
            };
            let result = reachability.attempt(reachability.fetch(send)).await.unwrap();
            match result {
                Ok(None) => assert!(answered),
                Err(Error::Status { .. }) => assert!(!answered),
                result => panic!("{result:?}"),
            }
            assert_eq!(count.get(), 2);
        }
    }

    #[tokio::test(start_paused = true)]
    async fn a_connected_fetch_is_sent_once() {
        let (_listener, client) = silent();
        let reachability = reachability(&client);
        let count = Cell::new(0);
        let send = || {
            count.set(count.get() + 1);
            let client = &client;
            async move {
                connect(client);
                sleep(EXTRA_CONNECTION_DELAY * 5).await;
                Ok(())
            }
        };
        reachability.attempt(reachability.fetch(send)).await.unwrap().unwrap();
        assert_eq!(count.get(), 1);
    }

    /// The first request fails to connect exactly when another one succeeds.
    #[tokio::test(start_paused = true)]
    async fn an_answer_wins_over_a_simultaneous_failure_to_connect() {
        let (_listener, client) = silent();
        // The order would otherwise be random, so try it a few times.
        for _ in 0..32 {
            let reachability = reachability(&client);
            let error = Cell::new(Some(client.fetch(b"k", b"s").await.unwrap_err()));
            let count = Cell::new(0);
            let send = || {
                count.set(count.get() + 1);
                let (is_first, count, error) = (count.get() == 1, &count, &error);
                async move {
                    if is_first {
                        std::future::poll_fn(|_| {
                            if count.get() == 2 { Poll::Ready(()) } else { Poll::Pending }
                        })
                        .await;
                        return Err(error.take().unwrap());
                    }
                    Ok(())
                }
            };
            reachability.fetch(send).await.unwrap();
        }
    }
}
