//! Client for the remote cache server API. Keys, values, and blobs are opaque
//! bytes; the caller decides what they contain.

pub mod auth;
#[cfg(test)]
mod test_server;

use std::{
    sync::{
        Arc,
        atomic::{AtomicBool, AtomicU32, Ordering},
    },
    time::{Duration, Instant},
};

use bytes::Bytes;
pub use reqwest::{
    Certificate, StatusCode,
    header::{HeaderMap, HeaderName, HeaderValue},
};
use reqwest::{
    Response,
    header::{CONTENT_TYPE, RETRY_AFTER},
    multipart::{Form, Part},
};
use serde::{Deserialize, Serialize};
use url::{ParseError, Url};
use vt_path::AbsolutePath;
use vt_str::Str;

use crate::auth::{Auth, AuthError, Operation};

/// Headers reserved for HTTP framing, routing, transport, or body encoding,
/// or for the protocol version that the client states, that cannot be
/// configured on a [`Client`].
pub const BLOCKED_HEADER_NAMES: &[&str] = &[
    "host",
    "content-length",
    "content-type",
    "content-encoding",
    "accept-encoding",
    "transfer-encoding",
    "connection",
    "keep-alive",
    "proxy-connection",
    "upgrade",
    "te",
    "trailer",
    "expect",
    "range",
    "proxy-authorization",
    PROTOCOL_HEADER,
];

/// The version of the server API this client speaks.
///
/// A server of version 2 keeps each entry in the [`Partition`] its writer's
/// credentials earn, answers a fetch from the partitions it names, accepts
/// stores from stacked pull requests and merge queue runs, lets a store share
/// the blob of an entry it fetched, and takes requests without
/// `secondary_key`.
pub const PROTOCOL_VERSION: u32 = 2;

/// The header in which each side states the protocol version it implements:
/// the client on every request, the server on every response. Clients and
/// servers of version 1 predate the header and send none.
const PROTOCOL_HEADER: &str = "vp-remote-cache-protocol";

/// The protocol version of a server whose answer carries no
/// [`PROTOCOL_HEADER`].
const UNSTATED_PROTOCOL_VERSION: u32 = 1;

/// [`Client::server_protocol`]'s state before the server's first answer.
const NO_ANSWER: u32 = u32::MAX;

/// Time allowed to establish a connection, including the TLS handshake.
const CONNECT_TIMEOUT: Duration = Duration::from_secs(10);

/// Time allowed for each read of a response. Until the response headers
/// arrive, it also bounds sending the request.
const READ_TIMEOUT: Duration = Duration::from_secs(60);

/// Total timeout for a single `POST /fetch` request. Fetches transfer small
/// metadata payloads, so bounding them to 10s lets a hung lookup retry once
/// within the caller's read retry budget instead of stalling for `READ_TIMEOUT`.
const FETCH_TIMEOUT: Duration = Duration::from_secs(10);

/// Idle timeout for pooled connections, kept below typical NAT and edge proxy
/// idle cutoffs to reduce stale-socket resets on reuse.
const POOL_IDLE_TIMEOUT: Duration = Duration::from_secs(30);

/// How often an HTTP/2 connection with fetches in flight pings the server.
const HTTP2_KEEP_ALIVE_INTERVAL: Duration = Duration::from_secs(5);

/// How long an HTTP/2 connection waits for a ping's answer before it closes.
/// With [`HTTP2_KEEP_ALIVE_INTERVAL`], a stalled connection closes within
/// [`FETCH_TIMEOUT`], so the retry of a fetch that timed out on it opens
/// another connection.
const HTTP2_KEEP_ALIVE_TIMEOUT: Duration = Duration::from_secs(5);

/// A failed remote cache operation. The messages name only the kind of
/// failure, so they are the same on every platform. The details, if any, are
/// in the source.
#[derive(Debug, thiserror::Error)]
pub enum Error {
    /// The endpoint isn't an HTTP or HTTPS URL that can have a path. The
    /// source is the parse error if it isn't a URL at all.
    #[error("invalid endpoint")]
    InvalidEndpoint(#[source] Option<ParseError>),
    /// A custom header is one of the [`BLOCKED_HEADER_NAMES`].
    #[error("header '{0}' cannot be configured on the remote cache client")]
    InvalidHeader(HeaderName),
    /// A custom header value is not a valid HTTP header value. The value
    /// itself is omitted to avoid leaking credentials.
    #[error("invalid value for remote cache header '{0}'")]
    InvalidHeaderValue(HeaderName),
    /// The HTTP client couldn't be created, for example because no root
    /// certificates could be loaded.
    #[error("failed to create the HTTP client")]
    HttpClient(#[source] reqwest::Error),
    /// The blob file couldn't be opened.
    #[error("failed to read the blob")]
    ReadBlob(#[source] std::io::Error),
    /// The request's credentials couldn't be obtained, so it wasn't sent.
    /// The source says why.
    #[error("failed to authenticate")]
    Auth(#[source] AuthError),
    /// No complete response arrived, for example because the connection
    /// failed, timed out, or closed before the whole body arrived. The source
    /// leaves out the request URL, because the endpoint may contain
    /// credentials, such as a token in its query.
    #[error("network error")]
    Network(#[source] reqwest::Error),
    /// The server responded with a status other than 200, or for a fetch,
    /// other than 200 or 404. The source is the message in the response body,
    /// if any.
    #[error("HTTP status {}", status.as_u16())]
    Status {
        /// The HTTP status code returned by the server.
        status: StatusCode,
        /// The message in the response body, if any.
        #[source]
        message: Option<ServerMessage>,
        /// Parsed delta-seconds `Retry-After` header, if present and valid.
        retry_after: Option<Duration>,
    },
    /// The body of a 200 fetch response isn't an exact or fallback match.
    #[error("malformed response")]
    MalformedResponse(#[source] ciborium::de::Error<std::io::Error>),
}

/// How a caller's retry, rate-limit, and circuit-breaker policy should treat a
/// failed remote cache request.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RetryHint {
    /// Failed locally before a request reached the endpoint (invalid endpoint,
    /// HTTP client construction, local blob read, or auth failure). Should not
    /// be retried and carries no signal about endpoint health.
    Local,
    /// Permanent response from the endpoint (such as `4xx` other than
    /// `408`/`429`, `501`/`505`/`511`, or a malformed response). Should not be
    /// retried, and indicates the endpoint is reachable.
    Permanent,
    /// Transient failure (`408 Request Timeout`) that can be retried with
    /// per-request backoff without counting toward a backend outage breaker.
    Transient,
    /// `429 Too Many Requests`: retryable, and callers may coordinate a shared
    /// cooldown across sibling requests using `retry_after` if present.
    RateLimited {
        /// Parsed delta-seconds `Retry-After` header, if present and valid.
        retry_after: Option<Duration>,
    },
    /// Transport or server outage (`Network` or retryable `5xx`): retryable
    /// with per-request backoff, and counts toward a backend outage breaker.
    /// Intentionally omits `Retry-After` so coarse server headers on `503` do
    /// not stall sibling requests.
    Outage,
}

impl Error {
    /// Classify this failure for a caller's retry, rate-limit, and
    /// circuit-breaker policy.
    #[must_use]
    pub const fn retry_hint(&self) -> RetryHint {
        match self {
            Self::Network(_) => RetryHint::Outage,
            Self::Status { status, retry_after, .. } => match status.as_u16() {
                408 => RetryHint::Transient,
                429 => RetryHint::RateLimited { retry_after: *retry_after },
                500 | 502..=504 | 506..=510 | 512..=599 => RetryHint::Outage,
                _ => RetryHint::Permanent,
            },
            Self::MalformedResponse(_) => RetryHint::Permanent,
            Self::InvalidEndpoint(_)
            | Self::InvalidHeader(_)
            | Self::InvalidHeaderValue(_)
            | Self::HttpClient(_)
            | Self::ReadBlob(_)
            | Self::Auth(_) => RetryHint::Local,
        }
    }
}

/// The message in the body of an error response.
#[derive(Debug, thiserror::Error)]
#[error("{0}")]
pub struct ServerMessage(Str);

/// A blob being downloaded.
#[derive(Debug)]
pub struct Download {
    response: Response,
}

impl Download {
    /// The next chunk of the blob, or `None` after the last one.
    ///
    /// # Errors
    ///
    /// Returns an error if the rest of the blob can't be read, for example
    /// because the connection closes before it all arrives.
    pub async fn chunk(&mut self) -> Result<Option<Bytes>, Error> {
        self.response.chunk().await.map_err(network_error)
    }
}

/// The name of the partition that holds the pushes to protected branches.
const PROTECTED: &str = "protected";

/// The prefix of the name of a branch's partition, before the branch.
const SHARED_PREFIX: &str = "shared:";

/// The prefix of the name of a merge queue commit's partition, before the
/// commit.
const QUEUE_PREFIX: &str = "queue:";

/// The name that stands for every `shared` partition in a fetch. No branch
/// has it: git allows no `*` in a ref name.
const ANY_SHARED: &str = "shared:*";

/// A partition of a server: the entries of the runs that one set of
/// credentials stands for. The server takes it from the credentials of each
/// store, so a writer can't choose it.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub enum Partition {
    /// `protected`: the pushes to a protected branch.
    Protected,
    /// `shared:<branch>`: the pull requests whose head is the branch.
    Shared(Str),
    /// `queue:<commit>`: the merge queue runs that build the commit.
    Queue(Str),
}

impl Partition {
    /// The partition `name` names, if it names one this client knows.
    #[must_use]
    pub fn from_name(name: &str) -> Option<Self> {
        if name == PROTECTED {
            return Some(Self::Protected);
        }
        if name == ANY_SHARED {
            return None;
        }
        if let Some(branch) = name.strip_prefix(SHARED_PREFIX) {
            return (!branch.is_empty()).then(|| Self::Shared(Str::from(branch)));
        }
        let commit = name.strip_prefix(QUEUE_PREFIX)?;
        (!commit.is_empty()).then(|| Self::Queue(Str::from(commit)))
    }

    /// The partition's name: what a fetch names it by, and what an entry
    /// states as its `class`.
    #[must_use]
    pub fn name(&self) -> Str {
        match self {
            Self::Protected => Str::from(PROTECTED),
            Self::Shared(branch) => vt_str::format!("{SHARED_PREFIX}{branch}"),
            Self::Queue(commit) => vt_str::format!("{QUEUE_PREFIX}{commit}"),
        }
    }
}

/// What a fetch accepts entries from.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub enum Accept {
    /// One partition.
    Partition(Partition),
    /// `shared:*`: every `shared` partition.
    AnyShared,
}

impl Accept {
    /// Whether an entry of `partition` is one this accepts.
    #[must_use]
    pub fn accepts(&self, partition: &Partition) -> bool {
        match self {
            Self::Partition(accepted) => accepted == partition,
            Self::AnyShared => matches!(partition, Partition::Shared(_)),
        }
    }

    /// The name a fetch states this by.
    #[must_use]
    pub fn name(&self) -> Str {
        match self {
            Self::Partition(partition) => partition.name(),
            Self::AnyShared => Str::from(ANY_SHARED),
        }
    }
}

impl Serialize for Accept {
    fn serialize<S: serde::Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        serializer.serialize_str(&self.name())
    }
}

/// The blob of an entry that a store adds.
#[derive(Clone, Copy, Debug)]
pub enum StoreBlob<'a> {
    /// The entry has no blob.
    None,
    /// The file at this path, which the store uploads.
    File(&'a AbsolutePath),
    /// The blob with this ID, which a fetch returned. The store uploads
    /// nothing, and the server keeps the blob for as long as the new entry.
    Shared(&'a str),
}

/// The fields a request carries: the ones a server of that version reads.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Shape {
    /// `secondary_key`, always empty, and no `accept`. A version 1 server
    /// requires the first and refuses the second.
    Version1,
    /// No `secondary_key`, and the partitions a fetch accepts.
    Version2,
}

/// The `metadata` part of a store request.
#[derive(Serialize)]
struct StoreMetadata<'a> {
    #[serde(with = "serde_bytes")]
    key: &'a [u8],
    #[serde(with = "serde_bytes")]
    value: &'a [u8],
    /// The ID of the blob the new entry shares, in place of a blob part.
    #[serde(skip_serializing_if = "Option::is_none")]
    blob_id: Option<&'a str>,
}

/// [`StoreMetadata`] in [`Shape::Version1`].
#[derive(Serialize)]
struct StoreMetadataVersion1<'a> {
    #[serde(with = "serde_bytes")]
    key: &'a [u8],
    #[serde(with = "serde_bytes")]
    secondary_key: &'a [u8],
    #[serde(with = "serde_bytes")]
    value: &'a [u8],
}

/// The key a fetch looks up, and what it accepts entries from.
#[derive(Serialize)]
struct FetchRequest<'a> {
    #[serde(with = "serde_bytes")]
    key: &'a [u8],
    accept: &'a [Accept],
}

/// [`FetchRequest`] in [`Shape::Version1`].
#[derive(Serialize)]
struct FetchRequestVersion1<'a> {
    #[serde(with = "serde_bytes")]
    key: &'a [u8],
    #[serde(with = "serde_bytes")]
    secondary_key: &'a [u8],
}

/// One of the entries stored under a key.
#[derive(Debug, PartialEq, Eq)]
pub struct Entry {
    /// The stored value.
    pub value: Vec<u8>,
    /// The ID to download the entry's blob with, if it has one.
    pub blob_id: Option<Str>,
    /// The partition that holds the entry, as the server states it in
    /// `class`. `None` from a server that states none: one of version 1.
    pub class: Option<Partition>,
}

/// An [`Entry`] as a response carries it.
#[derive(Deserialize)]
struct WireEntry {
    #[serde(with = "serde_bytes")]
    value: Vec<u8>,
    /// The field must be present, with null for no blob.
    #[serde(deserialize_with = "Option::deserialize")]
    blob_id: Option<Str>,
    #[serde(default)]
    class: Option<Str>,
}

/// The body of a 200 fetch response: an exact or fallback match.
#[derive(Debug, PartialEq, Eq, Deserialize)]
#[serde(try_from = "WireFetched")]
pub enum Fetched {
    /// The entries stored under the requested key, newest first within a
    /// partition.
    Exact {
        /// The entries of the partitions whose names this client can read.
        entries: Vec<Entry>,
    },
    /// No entry is stored under the requested key. A version 1 server
    /// associates a secondary key with the key it stored last, and answers
    /// with that key. The client sends an empty secondary key and reads this
    /// as a miss.
    Fallback {
        /// The key the fallback entry is stored under.
        key: Vec<u8>,
    },
}

/// A [`Fetched`] as a response carries it. Fields this client doesn't know
/// are ignored, so a later protocol version can add one.
#[derive(Deserialize)]
struct WireFetched {
    /// `exact` or `fallback`. A response without it is an exact match.
    #[serde(default)]
    kind: Option<Str>,
    #[serde(default)]
    entries: Option<Vec<WireEntry>>,
    #[serde(default, with = "serde_bytes")]
    key: Option<Vec<u8>>,
}

impl TryFrom<WireFetched> for Fetched {
    type Error = &'static str;

    fn try_from(WireFetched { kind, entries, key }: WireFetched) -> Result<Self, Self::Error> {
        match kind.as_deref() {
            Some("exact") | None => {
                let entries = entries.ok_or("an exact match has entries")?;
                if entries.is_empty() {
                    return Err("an exact match has at least one entry");
                }
                // An entry whose partition's name this client can't read is
                // skipped.
                let entries = entries
                    .into_iter()
                    .filter_map(|WireEntry { value, blob_id, class }| {
                        let class = match class {
                            Some(name) => Some(Partition::from_name(&name)?),
                            None => None,
                        };
                        Some(Entry { value, blob_id, class })
                    })
                    .collect();
                Ok(Self::Exact { entries })
            }
            Some("fallback") => Ok(Self::Fallback { key: key.ok_or("a fallback names a key")? }),
            Some(_) => Err("unknown kind of fetch response"),
        }
    }
}

/// How remote cache requests verify certificates.
///
/// The embedding process (such as vp) fills it, so remote cache requests trust
/// the same certificates as its other requests.
#[derive(Clone, Debug, Default)]
pub struct TlsConfig {
    /// The certificates trusted as roots.
    pub roots: TlsRoots,
    /// Accept any server certificate, whatever `roots` holds. For diagnosing
    /// TLS failures.
    pub danger_accept_invalid_certs: bool,
}

/// The certificates remote cache requests trust as roots.
#[derive(Clone, Debug)]
pub enum TlsRoots {
    /// The system trust store, plus `extra`.
    System {
        /// Certificates trusted together with the system trust store.
        extra: Vec<Certificate>,
    },
    /// These certificates alone, skipping the system trust store. For targets
    /// where the system trust store is unavailable, such as Android outside an
    /// app. An empty list trusts no server.
    Only(Vec<Certificate>),
}

impl Default for TlsRoots {
    fn default() -> Self {
        Self::System { extra: Vec::new() }
    }
}

/// A client for one remote cache endpoint.
///
/// Each method sends a single request and leaves retry, rate-limit,
/// circuit-breaker, and concurrency policies to the caller.
///
/// Fetches are small and come in bursts, so they share one HTTP/2 connection
/// where the server offers HTTP/2, and use pooled HTTP/1.1 connections where
/// it doesn't. Stores and blob downloads carry large bodies and always use
/// pooled HTTP/1.1 connections: an upload that stalls or fails then takes no
/// fetch with it.
#[derive(Debug)]
pub struct Client {
    /// Sends stores, blob downloads and `auth`'s own requests, over HTTP/1.1.
    http: reqwest::Client,
    /// Sends fetches, over HTTP/2 where the server offers it.
    fetch_http: reqwest::Client,
    auth: Arc<dyn Auth>,
    /// Custom headers sent on every remote cache request, with every value
    /// marked sensitive. Kept off `http`'s `default_headers` so `auth` token
    /// requests (such as GitHub Actions OIDC) never send them.
    headers: HeaderMap,
    fetch_url: Url,
    store_url: Url,
    /// `{endpoint}/blob`, to which each download appends a blob ID.
    blob_url: Url,
    /// The lowest protocol version the server's answers stated so far, or
    /// [`NO_ANSWER`].
    server_protocol: AtomicU32,
    /// Held by the first fetch until it ends, so the fetches that start with
    /// it wait for it. See [`Client::fetch`].
    first_fetch: tokio::sync::Mutex<()>,
    /// Whether the first fetch ended, with an answer or without.
    first_fetch_ended: AtomicBool,
}

impl Client {
    /// Create a client for `endpoint`, a base URL that may include a
    /// namespace path, such as `https://cache.example.com/projects/my-project`.
    /// Each cache request carries `headers` along with any headers that `auth`
    /// supplies for it. `headers` are never sent on requests `auth` makes with
    /// the client's HTTP client (such as GitHub Actions OIDC token requests).
    /// Every request, `auth`'s included, verifies certificates as `tls`
    /// configures.
    ///
    /// # Errors
    ///
    /// Returns [`Error::InvalidEndpoint`] if `endpoint` isn't a usable URL,
    /// [`Error::InvalidHeader`] if `headers` contains a reserved HTTP
    /// framing/transport header, or [`Error::HttpClient`] if the HTTP client
    /// can't be created.
    pub fn new(
        endpoint: &str,
        auth: Arc<dyn Auth>,
        headers: HeaderMap,
        tls: &TlsConfig,
    ) -> Result<Self, Error> {
        let endpoint = parse_endpoint(endpoint)?;
        let fetch_url = route_url(&endpoint, "fetch")?;
        let store_url = route_url(&endpoint, "store")?;
        let blob_url = route_url(&endpoint, "blob")?;

        let mut sanitized_headers = HeaderMap::with_capacity(headers.len());
        let mut current_name: Option<HeaderName> = None;
        for (name, mut value) in headers {
            if let Some(name) = name {
                if BLOCKED_HEADER_NAMES.contains(&name.as_str()) {
                    return Err(Error::InvalidHeader(name));
                }
                current_name = Some(name);
            }
            value.set_sensitive(true);
            if let Some(name) = current_name.clone() {
                sanitized_headers.append(name, value);
            }
        }

        // reqwest configures rustls with the process's default crypto provider.
        // Installing fails if the embedding process (such as vp) already
        // installed one, and reqwest then uses that provider. Windows uses
        // SChannel instead.
        #[cfg(not(windows))]
        let _ = crypto_provider().install_default();
        // A redirect fails like any other status. Following one could turn a
        // store into a GET of a login page that responds with 200. reqwest's
        // default 15s TCP keep-alive stays enabled.
        let builder = || {
            let builder = reqwest::Client::builder()
                .connect_timeout(CONNECT_TIMEOUT)
                .read_timeout(READ_TIMEOUT)
                .pool_idle_timeout(POOL_IDLE_TIMEOUT)
                .redirect(reqwest::redirect::Policy::none())
                .tls_danger_accept_invalid_certs(tls.danger_accept_invalid_certs);
            let builder = match &tls.roots {
                TlsRoots::System { extra } => builder.tls_certs_merge(extra.iter().cloned()),
                TlsRoots::Only(roots) => builder.tls_certs_only(roots.iter().cloned()),
            };
            // reqwest picks native-tls whenever another crate in the build
            // enables it, so name the backend this crate configures.
            #[cfg(windows)]
            let builder = builder.tls_backend_native();
            #[cfg(not(windows))]
            let builder = builder.tls_backend_rustls();
            builder
        };
        // Uploads and downloads get a socket each, so one that stalls or
        // fails takes no other request with it.
        let http = builder().http1_only().build().map_err(Error::HttpClient)?;
        // This client offers HTTP/2 in its TLS handshake and falls back to
        // HTTP/1.1. Fetches that start before any connection is open each
        // open one. The first that turns out to be HTTP/2 then carries every
        // fetch, and the others close. Pings stop while no fetch is in
        // flight, and the idle timeout closes the connection.
        let fetch_http = builder()
            .http2_keep_alive_interval(HTTP2_KEEP_ALIVE_INTERVAL)
            .http2_keep_alive_timeout(HTTP2_KEEP_ALIVE_TIMEOUT)
            .http2_keep_alive_while_idle(false)
            .build()
            .map_err(Error::HttpClient)?;
        Ok(Self {
            http,
            fetch_http,
            auth,
            headers: sanitized_headers,
            fetch_url,
            store_url,
            blob_url,
            server_protocol: AtomicU32::new(NO_ANSWER),
            first_fetch: tokio::sync::Mutex::new(()),
            first_fetch_ended: AtomicBool::new(false),
        })
    }

    /// The protocol version the server implements, going by its answers to
    /// the fetches and stores so far: the lowest version they stated, and 1
    /// for an answer that stated none. `None` before the first such answer.
    #[must_use]
    pub fn server_protocol(&self) -> Option<u32> {
        let version = self.server_protocol.load(Ordering::Relaxed);
        (version != NO_ANSWER).then_some(version)
    }

    /// Take the server's protocol version from `response`. `answers` are the
    /// statuses with which the server itself answers the request. A response
    /// with another status and no version may come from a proxy in front of
    /// the server, and says nothing about it.
    fn note_protocol(&self, response: &Response, answers: &[StatusCode]) {
        let version = match stated_protocol(response) {
            Some(version) => version,
            None if answers.contains(&response.status()) => UNSTATED_PROTOCOL_VERSION,
            None => return,
        };
        self.server_protocol.fetch_min(version, Ordering::Relaxed);
    }

    async fn request_headers(&self, operation: Operation) -> Result<HeaderMap, Error> {
        let mut headers = self.headers.clone();
        let auth_headers = self.auth.headers(operation, &self.http).await.map_err(Error::Auth)?;
        let mut current_name: Option<HeaderName> = None;
        for (name, value) in auth_headers {
            if let Some(name) = name {
                headers.insert(name.clone(), value);
                current_name = Some(name);
            } else if let Some(name) = current_name.clone() {
                headers.append(name, value);
            }
        }
        // The version the client implements, whatever shape the request has:
        // it says which answers the client reads.
        headers
            .insert(HeaderName::from_static(PROTOCOL_HEADER), HeaderValue::from(PROTOCOL_VERSION));
        Ok(headers)
    }

    /// The shape of the next request: version 1's for a server whose answers
    /// say it is one, and version 2's otherwise.
    fn shape(&self) -> Shape {
        if self.server_protocol() == Some(UNSTATED_PROTOCOL_VERSION) {
            Shape::Version1
        } else {
            Shape::Version2
        }
    }

    /// Fetch the entries stored under `key` with `POST {endpoint}/fetch`,
    /// from the partitions `accept` names, in the order it names them.
    /// Returns `None` for a 404 response, which means no such entry is
    /// stored under it.
    ///
    /// The first fetch goes alone, and the ones that start with it wait
    /// until it ends. It opens the HTTP/2 connection the others share, where
    /// fetches that find none open would open one each, and its answer says
    /// which shape the server takes. A version 1 server answers a version 2
    /// request with 400 and no version: the request is then sent again in
    /// version 1's shape, which carries no `accept`.
    ///
    /// # Errors
    ///
    /// Returns an error if the credentials can't be obtained, the request
    /// fails, the server responds with a status other than 200 or 404, or the
    /// body of a 200 response isn't an exact or fallback match.
    #[tracing::instrument(level = "debug", skip_all)]
    pub async fn fetch(&self, key: &[u8], accept: &[Accept]) -> Result<Option<Fetched>, Error> {
        let alone = if self.first_fetch_ended.load(Ordering::Relaxed) {
            None
        } else {
            let first = self.first_fetch.lock().await;
            (!self.first_fetch_ended.load(Ordering::Relaxed)).then_some(first)
        };
        let fetched = match self.fetch_as(key, accept, self.shape()).await {
            Err(Failure { refused_shape: true, .. }) => {
                tracing::debug!("the server refused a version 2 fetch, sending version 1's");
                self.fetch_as(key, accept, Shape::Version1).await
            }
            fetched => fetched,
        };
        if alone.is_some() {
            self.first_fetch_ended.store(true, Ordering::Relaxed);
        }
        drop(alone);
        fetched.map_err(|failure| failure.error)
    }

    async fn fetch_as(
        &self,
        key: &[u8],
        accept: &[Accept],
        shape: Shape,
    ) -> Result<Option<Fetched>, Failure> {
        let start = Instant::now();
        let headers = self.request_headers(Operation::Fetch).await?;
        let body = match shape {
            Shape::Version1 => encode_cbor(&FetchRequestVersion1 { key, secondary_key: &[] }),
            Shape::Version2 => encode_cbor(&FetchRequest { key, accept }),
        };
        let response = self
            .fetch_http
            .post(self.fetch_url.clone())
            .headers(headers)
            .header(CONTENT_TYPE, "application/cbor")
            .timeout(FETCH_TIMEOUT)
            .body(body)
            .send()
            .await
            .map_err(network_error)?;
        log_response(&response, start);
        self.note_protocol(&response, &[StatusCode::OK, StatusCode::NOT_FOUND]);
        if response.status() == StatusCode::NOT_FOUND {
            // Read the body so the connection can be reused. It doesn't matter
            // if that fails, because the status alone is the answer.
            let _ = response.bytes().await;
            return Ok(None);
        }
        let refused_shape = shape == Shape::Version2 && refuses_shape(&response);
        // A server that keeps partitions states the partition of each entry.
        let states_classes = stated_protocol(&response).is_some_and(|version| version >= 2);
        let body = check_status(response)
            .await
            .map_err(|error| Failure { error, refused_shape })?
            .bytes()
            .await
            .map_err(network_error)?;
        tracing::debug!(
            bytes = body.len(),
            elapsed = ?start.elapsed(),
            "remote cache fetch received"
        );
        Ok(match decode_fetched(&body)? {
            Fetched::Exact { mut entries } => {
                // The server answers from the partitions the request names.
                // An entry of another partition, or of none where the server
                // keeps partitions, isn't one the caller accepts.
                let position = |entry: &Entry| {
                    let partition = entry.class.as_ref()?;
                    accept.iter().position(|accepted| accepted.accepts(partition))
                };
                entries.retain(|entry| match &entry.class {
                    Some(_) => position(entry).is_some(),
                    None => !states_classes,
                });
                entries.sort_by_key(position);
                (!entries.is_empty()).then_some(Fetched::Exact { entries })
            }
            fallback @ Fetched::Fallback { .. } => Some(fallback),
        })
    }

    /// Start downloading the blob `blob_id` with
    /// `GET {endpoint}/blob/{blob_id}`. Its chunks are read from the returned
    /// [`Download`] as they arrive.
    ///
    /// # Errors
    ///
    /// Returns an error if the credentials can't be obtained, the request
    /// fails, or the server responds with a status other than 200.
    #[tracing::instrument(level = "debug", skip_all)]
    pub async fn download(&self, blob_id: &str) -> Result<Download, Error> {
        let start = Instant::now();
        let mut url = self.blob_url.clone();
        url.path_segments_mut().map_err(|()| Error::InvalidEndpoint(None))?.push(blob_id);
        let headers = self.request_headers(Operation::Download).await?;
        let response = self.http.get(url).headers(headers).send().await.map_err(network_error)?;
        log_response(&response, start);
        Ok(Download { response: check_status(response).await? })
    }

    /// Store `value` under `key` with `POST {endpoint}/store`, with `blob` as
    /// its blob. The server keeps the entry in the partition that the
    /// request's credentials earn.
    ///
    /// A store that a version 1 server refuses for its shape is sent again in
    /// version 1's, as [`Self::fetch`] does. A store that shares a blob isn't:
    /// a version 1 server would keep the entry without one.
    ///
    /// # Errors
    ///
    /// Returns an error if the credentials can't be obtained, the blob file
    /// can't be opened, the request fails, or the server responds with a
    /// status other than 200.
    #[tracing::instrument(level = "debug", skip_all)]
    pub async fn store(&self, key: &[u8], value: &[u8], blob: StoreBlob<'_>) -> Result<(), Error> {
        let shares_blob = matches!(blob, StoreBlob::Shared(_));
        let shape = if shares_blob { Shape::Version2 } else { self.shape() };
        let stored = match self.store_as(key, value, blob, shape).await {
            Err(Failure { refused_shape: true, .. }) if !shares_blob => {
                tracing::debug!("the server refused a version 2 store, sending version 1's");
                self.store_as(key, value, blob, Shape::Version1).await
            }
            stored => stored,
        };
        stored.map_err(|failure| failure.error)
    }

    async fn store_as(
        &self,
        key: &[u8],
        value: &[u8],
        blob: StoreBlob<'_>,
        shape: Shape,
    ) -> Result<(), Failure> {
        let start = Instant::now();
        let headers = self.request_headers(Operation::Store).await?;
        let auth = start.elapsed();
        let metadata = match shape {
            Shape::Version1 => {
                encode_cbor(&StoreMetadataVersion1 { key, secondary_key: &[], value })
            }
            Shape::Version2 => {
                let blob_id = match blob {
                    StoreBlob::Shared(blob_id) => Some(blob_id),
                    StoreBlob::None | StoreBlob::File(_) => None,
                };
                encode_cbor(&StoreMetadata { key, value, blob_id })
            }
        };
        let mut form = Form::new().part("metadata", metadata_part(metadata));
        let blob_bytes = if let StoreBlob::File(blob) = blob {
            let (part, length) = blob_part(blob).await?;
            form = form.part("blob", part);
            Some(length)
        } else {
            None
        };
        tracing::debug!(
            value_bytes = value.len(),
            blob_bytes,
            ?auth,
            "sending a remote cache store"
        );
        let response = self
            .http
            .post(self.store_url.clone())
            .headers(headers)
            .multipart(form)
            .send()
            .await
            .map_err(network_error)?;
        log_response(&response, start);
        self.note_protocol(&response, &[StatusCode::OK]);
        let refused_shape = shape == Shape::Version2 && refuses_shape(&response);
        // The response's blob ID isn't needed. Read the body anyway, so the
        // connection can be reused.
        check_status(response)
            .await
            .map_err(|error| Failure { error, refused_shape })?
            .bytes()
            .await
            .map_err(network_error)?;
        Ok(())
    }
}

/// A request that failed.
struct Failure {
    error: Error,
    /// The request was in [`Shape::Version2`] and the answer was a 400 that
    /// states no protocol version: what a version 1 server answers to a
    /// field it doesn't know or to a missing `secondary_key`.
    refused_shape: bool,
}

impl From<Error> for Failure {
    fn from(error: Error) -> Self {
        Self { error, refused_shape: false }
    }
}

/// The protocol version `response` states, if it states a valid one.
fn stated_protocol(response: &Response) -> Option<u32> {
    response
        .headers()
        .get(PROTOCOL_HEADER)
        .and_then(|value| value.to_str().ok())
        .and_then(|value| value.trim().parse::<u32>().ok())
        .filter(|version| *version > 0)
}

/// Whether `response` may be a version 1 server refusing a request for its
/// shape.
fn refuses_shape(response: &Response) -> bool {
    response.status() == StatusCode::BAD_REQUEST && stated_protocol(response).is_none()
}

/// The rustls crypto provider for remote cache requests: aws-lc-rs with the
/// key exchange groups of ring, the provider that the other HTTP clients of vp
/// install. Whichever of the two the process installs first, every request
/// offers the same groups.
///
/// aws-lc-rs verifies ECDSA signatures from P-521 keys and with SHA-512, which
/// ring can't. TLS-intercepting proxies may issue such certificates.
#[cfg(not(windows))]
fn crypto_provider() -> rustls::crypto::CryptoProvider {
    use rustls::crypto::aws_lc_rs::{default_provider, kx_group};

    rustls::crypto::CryptoProvider {
        // The aws-lc-rs default also offers X25519MLKEM768, last and without
        // a key share. A server that prefers it replies with a
        // HelloRetryRequest, which costs a round trip on each new connection.
        kx_groups: vec![kx_group::X25519, kx_group::SECP256R1, kx_group::SECP384R1],
        ..default_provider()
    }
}

/// Log the status and length of `response`, and the time since `start`, when
/// the operation started. The request URL is left out, since the endpoint may
/// contain credentials.
fn log_response(response: &Response, start: Instant) {
    tracing::debug!(
        status = response.status().as_u16(),
        content_length = response.content_length(),
        elapsed = ?start.elapsed(),
        "remote cache responded"
    );
}

/// Parse an integer delta-seconds `Retry-After` header. Non-numeric values
/// (including HTTP dates) return `None`.
fn parse_retry_after(headers: &HeaderMap) -> Option<Duration> {
    let value = headers.get(RETRY_AFTER)?.to_str().ok()?.trim();
    let seconds: u64 = value.parse().ok()?;
    Some(Duration::from_secs(seconds))
}

/// Only HTTP 200 counts as success. For other statuses, the error includes the
/// message in the response body and any valid integer `Retry-After` header.
async fn check_status(response: Response) -> Result<Response, Error> {
    let status = response.status();
    if status == StatusCode::OK {
        return Ok(response);
    }
    let retry_after = parse_retry_after(response.headers());
    let message = response.text().await.ok().and_then(|text| {
        let text = text.trim();
        (!text.is_empty()).then(|| ServerMessage(Str::from(text)))
    });
    Err(Error::Status { status, message, retry_after })
}

fn network_error(err: reqwest::Error) -> Error {
    Error::Network(err.without_url())
}

fn decode_fetched(body: &[u8]) -> Result<Fetched, Error> {
    ciborium::from_reader(body).map_err(Error::MalformedResponse)
}

fn parse_endpoint(endpoint: &str) -> Result<Url, Error> {
    let url = Url::parse(endpoint).map_err(|err| Error::InvalidEndpoint(Some(err)))?;
    if !matches!(url.scheme(), "http" | "https") {
        return Err(Error::InvalidEndpoint(None));
    }
    Ok(url)
}

/// Append `route` to the endpoint's path, keeping its namespace path.
fn route_url(endpoint: &Url, route: &str) -> Result<Url, Error> {
    let mut url = endpoint.clone();
    url.path_segments_mut().map_err(|()| Error::InvalidEndpoint(None))?.pop_if_empty().push(route);
    Ok(url)
}

fn encode_cbor(value: &impl Serialize) -> Vec<u8> {
    let mut bytes = Vec::new();
    ciborium::into_writer(value, &mut bytes).expect("encoding byte strings into a Vec can't fail");
    bytes
}

fn metadata_part(metadata: Vec<u8>) -> Part {
    Part::bytes(metadata).mime_str("application/cbor").expect("valid MIME type")
}

/// The blob part streamed from the file at `path`, and its length.
async fn blob_part(path: &AbsolutePath) -> Result<(Part, u64), Error> {
    let file = tokio::fs::File::open(path).await.map_err(Error::ReadBlob)?;
    let length = file.metadata().await.map_err(Error::ReadBlob)?.len();
    let part = Part::stream_with_length(file, length)
        .mime_str("application/octet-stream")
        .expect("valid MIME type");
    Ok((part, length))
}

#[cfg(test)]
mod tests {
    use std::{io::Read as _, net::TcpListener};

    use reqwest::header::{HeaderName, HeaderValue};
    use vt_path::AbsolutePathBuf;

    use super::*;
    use crate::{
        auth::{Anonymous, AuthHeaders},
        test_server::{
            TestCa, contains, no_request_waiting, read_request, serve_once, serve_raw_once,
            serve_tls_once,
        },
    };

    fn store_url(endpoint: &str) -> Result<Url, Error> {
        route_url(&parse_endpoint(endpoint)?, "store")
    }

    #[test]
    fn store_url_keeps_the_namespace_path() {
        for (endpoint, expected) in [
            ("http://cache.example/projects/test", "http://cache.example/projects/test/store"),
            ("http://cache.example/projects/test/", "http://cache.example/projects/test/store"),
            ("https://cache.example", "https://cache.example/store"),
            ("https://cache.example/ns?token=a", "https://cache.example/ns/store?token=a"),
        ] {
            assert_eq!(store_url(endpoint).unwrap().as_str(), expected, "{endpoint}");
        }
    }

    /// On Linux, rustls verifies the signatures in a certificate chain itself;
    /// macOS and Windows leave that to the OS. A TLS-intercepting proxy may
    /// sign with an ECDSA P-521 key or with SHA-512.
    #[cfg(not(windows))]
    #[test]
    fn crypto_provider_verifies_ecdsa_p521_and_sha512_certificate_signatures() {
        use rustls::pki_types::alg_id;

        let algorithms = crypto_provider().signature_verification_algorithms.all;
        for (name, public_key, signature) in [
            ("P-521 key, SHA-512", alg_id::ECDSA_P521, alg_id::ECDSA_SHA512),
            ("P-521 key, SHA-384", alg_id::ECDSA_P521, alg_id::ECDSA_SHA384),
            ("P-521 key, SHA-256", alg_id::ECDSA_P521, alg_id::ECDSA_SHA256),
            ("P-384 key, SHA-512", alg_id::ECDSA_P384, alg_id::ECDSA_SHA512),
            ("P-256 key, SHA-512", alg_id::ECDSA_P256, alg_id::ECDSA_SHA512),
        ] {
            assert!(
                algorithms.iter().any(|algorithm| {
                    algorithm.public_key_alg_id() == public_key
                        && algorithm.signature_alg_id() == signature
                }),
                "{name}"
            );
        }
    }

    #[test]
    fn rejects_endpoints_that_are_not_http_urls() {
        for endpoint in ["cache.example/projects/test", "ftp://cache.example", "mailto:a@b.example"]
        {
            let client =
                Client::new(endpoint, Arc::new(Anonymous), HeaderMap::new(), &TlsConfig::default());
            assert!(matches!(client, Err(Error::InvalidEndpoint(_))), "{endpoint}");
        }
    }

    /// What a run that accepts every entry names: `protected` and every
    /// `shared` partition.
    const BOTH: &[Accept] = &[Accept::Partition(Partition::Protected), Accept::AnyShared];

    fn shared(branch: &str) -> Partition {
        Partition::Shared(Str::from(branch))
    }

    fn queue(commit: &str) -> Partition {
        Partition::Queue(Str::from(commit))
    }

    #[test]
    fn a_partition_is_read_from_its_name() {
        for (name, partition) in [
            ("protected", Some(Partition::Protected)),
            ("shared:feature", Some(shared("feature"))),
            ("shared:a/b:c", Some(shared("a/b:c"))),
            ("queue:5aeb9d01", Some(queue("5aeb9d01"))),
            // The name of every `shared` partition is the name of none.
            ("shared:*", None),
            ("shared:", None),
            ("queue:", None),
            ("shared", None),
            ("release", None),
            ("", None),
        ] {
            assert_eq!(Partition::from_name(name), partition, "{name}");
            if let Some(partition) = partition {
                assert_eq!(partition.name(), name);
            }
        }
    }

    #[test]
    fn every_shared_partition_is_accepted_by_one_name() {
        let any = Accept::AnyShared;
        assert_eq!(any.name(), "shared:*");
        assert!(any.accepts(&shared("feature")));
        assert!(!any.accepts(&Partition::Protected));
        assert!(!any.accepts(&queue("feature")));

        let feature = Accept::Partition(shared("feature"));
        assert_eq!(feature.name(), "shared:feature");
        assert!(feature.accepts(&shared("feature")));
        assert!(!feature.accepts(&shared("other")));
        assert!(!feature.accepts(&queue("feature")));
    }

    #[test]
    fn metadata_is_a_cbor_map_of_byte_strings() {
        let metadata = StoreMetadata { key: b"k", value: &[0x00, 0xff], blob_id: None };
        let mut expected = vec![0xa2];
        expected.extend(b"\x63key\x41k");
        expected.extend(b"\x65value\x42\x00\xff");
        assert_eq!(encode_cbor(&metadata), expected);

        // A store that shares a blob names it.
        let metadata = StoreMetadata { key: b"k", value: b"v", blob_id: Some("b1") };
        let mut expected = vec![0xa3];
        expected.extend(b"\x63key\x41k");
        expected.extend(b"\x65value\x41v");
        expected.extend(b"\x67blob_id\x62b1");
        assert_eq!(encode_cbor(&metadata), expected);

        // A version 1 server requires the secondary key.
        let metadata = StoreMetadataVersion1 { key: b"k", secondary_key: b"", value: b"v" };
        let mut expected = vec![0xa3];
        expected.extend(b"\x63key\x41k");
        expected.extend(b"\x6dsecondary_key\x40");
        expected.extend(b"\x65value\x41v");
        assert_eq!(encode_cbor(&metadata), expected);
    }

    #[test]
    fn a_fetch_names_the_partitions_it_accepts() {
        let mut expected = vec![0xa2];
        expected.extend(b"\x63key\x41k");
        expected.extend(b"\x66accept\x82\x69protected\x68shared:*");
        assert_eq!(encode_cbor(&FetchRequest { key: b"k", accept: BOTH }), expected);

        let accept = [
            Accept::Partition(Partition::Protected),
            Accept::Partition(queue("c1")),
            Accept::Partition(shared("feature")),
        ];
        let mut expected = vec![0xa2];
        expected.extend(b"\x63key\x41k");
        expected.extend(b"\x66accept\x83\x69protected\x68queue:c1\x6eshared:feature");
        assert_eq!(encode_cbor(&FetchRequest { key: b"k", accept: &accept }), expected);

        // A version 1 server refuses a field it doesn't know.
        let mut expected = vec![0xa2];
        expected.extend(b"\x63key\x41k");
        expected.extend(b"\x6dsecondary_key\x40");
        assert_eq!(encode_cbor(&FetchRequestVersion1 { key: b"k", secondary_key: b"" }), expected);
    }

    fn cbor_map(fields: Vec<(&str, ciborium::Value)>) -> Vec<u8> {
        let map = fields.into_iter().map(|(name, value)| (name.into(), value)).collect();
        encode_cbor(&ciborium::Value::Map(map))
    }

    fn cbor_value(fields: Vec<(&str, ciborium::Value)>) -> ciborium::Value {
        ciborium::Value::Map(fields.into_iter().map(|(name, value)| (name.into(), value)).collect())
    }

    /// A fetch response with an exact match of `entries`.
    fn exact(entries: Vec<ciborium::Value>) -> Vec<u8> {
        cbor_map(vec![("kind", "exact".into()), ("entries", ciborium::Value::Array(entries))])
    }

    #[test]
    fn decodes_each_kind_of_fetch_response() {
        let bytes = |bytes: &[u8]| ciborium::Value::Bytes(bytes.to_vec());
        let entries = exact(vec![
            cbor_value(vec![("value", bytes(b"\x00newest")), ("blob_id", "2".into())]),
            cbor_value(vec![("blob_id", ciborium::Value::Null), ("value", bytes(b"older"))]),
        ]);
        assert_eq!(
            decode_fetched(&entries).unwrap(),
            Fetched::Exact {
                entries: vec![
                    Entry {
                        value: b"\x00newest".to_vec(),
                        blob_id: Some(Str::from("2")),
                        class: None,
                    },
                    Entry { value: b"older".to_vec(), blob_id: None, class: None },
                ]
            }
        );

        let fallback = cbor_map(vec![
            ("kind", "fallback".into()),
            ("key", bytes(b"stored key")),
            ("value", bytes(b"value")),
            ("blob_id", "2".into()),
        ]);
        assert_eq!(
            decode_fetched(&fallback).unwrap(),
            Fetched::Fallback { key: b"stored key".to_vec() }
        );
    }

    /// A server that keeps partitions states each entry's partition in
    /// `class`. An entry whose partition's name this client can't read is
    /// skipped, and so is a field it doesn't know: a later protocol version
    /// can add either.
    #[test]
    fn entries_carry_the_partition_the_server_states() {
        let entry = |value: &[u8], class: &str| {
            cbor_value(vec![
                ("value", ciborium::Value::Bytes(value.to_vec())),
                ("blob_id", ciborium::Value::Null),
                ("class", class.into()),
                ("stored_at", 1.into()),
            ])
        };
        let entries = vec![
            entry(b"p", "protected"),
            entry(b"r", "release"),
            entry(b"s", "shared:feature"),
            entry(b"a", "shared:*"),
            entry(b"q", "queue:c1"),
        ];
        let expected = Fetched::Exact {
            entries: vec![
                Entry { value: b"p".to_vec(), blob_id: None, class: Some(Partition::Protected) },
                Entry { value: b"s".to_vec(), blob_id: None, class: Some(shared("feature")) },
                Entry { value: b"q".to_vec(), blob_id: None, class: Some(queue("c1")) },
            ],
        };
        assert_eq!(decode_fetched(&exact(entries.clone())).unwrap(), expected);
        // A response that names no kind is an exact match.
        let unnamed = cbor_map(vec![
            ("entries", ciborium::Value::Array(entries)),
            ("next", ciborium::Value::Null),
        ]);
        assert_eq!(decode_fetched(&unnamed).unwrap(), expected);
        // Entries of unknown classes alone leave none, which isn't malformed.
        assert_eq!(
            decode_fetched(&exact(vec![entry(b"r", "release")])).unwrap(),
            Fetched::Exact { entries: Vec::new() }
        );
    }

    /// A version 2 server answers a fetch in the shape the client of protocol
    /// version 1 decodes, whose types these are. That client requires
    /// `kind`, and it ignores each entry's `class`.
    #[test]
    fn a_version_1_client_reads_a_version_2_fetch_response() {
        #[derive(Debug, PartialEq, Eq, Deserialize)]
        struct Version1Entry {
            #[serde(with = "serde_bytes")]
            value: Vec<u8>,
            #[serde(deserialize_with = "Option::deserialize")]
            blob_id: Option<Str>,
        }
        #[derive(Debug, PartialEq, Eq, Deserialize)]
        #[serde(tag = "kind", rename_all = "snake_case")]
        enum Version1Fetched {
            Exact { entries: Vec<Version1Entry> },
        }

        let entry = |value: &[u8], blob_id: ciborium::Value| {
            cbor_value(vec![
                ("value", ciborium::Value::Bytes(value.to_vec())),
                ("blob_id", blob_id),
                ("class", "protected".into()),
            ])
        };
        let entries = vec![entry(b"newest", "2".into()), entry(b"older", ciborium::Value::Null)];
        let fetched: Version1Fetched =
            ciborium::from_reader(exact(entries.clone()).as_slice()).unwrap();
        assert_eq!(
            fetched,
            Version1Fetched::Exact {
                entries: vec![
                    Version1Entry { value: b"newest".to_vec(), blob_id: Some(Str::from("2")) },
                    Version1Entry { value: b"older".to_vec(), blob_id: None },
                ]
            }
        );

        // The same entries without `kind`, which this client reads, are no
        // response to that one.
        let unnamed = cbor_map(vec![("entries", ciborium::Value::Array(entries))]);
        assert!(matches!(decode_fetched(&unnamed).unwrap(), Fetched::Exact { .. }));
        assert!(ciborium::from_reader::<Version1Fetched, _>(unnamed.as_slice()).is_err());
    }

    #[test]
    fn rejects_malformed_fetch_responses() {
        for body in [
            b"\xffnot cbor".to_vec(),
            cbor_map(vec![("kind", "unknown".into())]),
            // A miss is a 404 response, not a kind.
            cbor_map(vec![("kind", "not_found".into())]),
            // An exact match has at least one entry.
            exact(vec![]),
            // The entries must be a list, not the single entry that earlier servers sent.
            cbor_map(vec![
                ("kind", "exact".into()),
                ("value", ciborium::Value::Bytes(b"value".to_vec())),
                ("blob_id", ciborium::Value::Null),
            ]),
            // The value must be a byte string.
            exact(vec![cbor_value(vec![("value", 1.into()), ("blob_id", ciborium::Value::Null)])]),
            // `blob_id` is nullable, but it must be present.
            exact(vec![cbor_value(vec![("value", ciborium::Value::Bytes(b"value".to_vec()))])]),
        ] {
            let error = decode_fetched(&body).unwrap_err();
            assert!(matches!(error, Error::MalformedResponse(_)), "{error:?}");
            assert_eq!(error.to_string(), "malformed response");
        }
    }

    #[test]
    fn parse_retry_after_handles_valid_and_invalid_values() {
        let header = |value: &str| {
            HeaderMap::from_iter([(RETRY_AFTER, HeaderValue::from_str(value).unwrap())])
        };
        assert_eq!(parse_retry_after(&HeaderMap::new()), None);
        assert_eq!(parse_retry_after(&header("0")), Some(Duration::ZERO));
        assert_eq!(parse_retry_after(&header(" 4 ")), Some(Duration::from_secs(4)));
        assert_eq!(parse_retry_after(&header("60")), Some(Duration::from_secs(60)));
        assert_eq!(parse_retry_after(&header("-1")), None);
        assert_eq!(parse_retry_after(&header("Wed, 21 Oct 2026 07:28:00 GMT")), None);
    }

    #[test]
    fn error_retry_hint_handles_statuses_correctly() {
        let status_err = |code: u16, retry_after: Option<Duration>| Error::Status {
            status: StatusCode::from_u16(code).unwrap(),
            message: None,
            retry_after,
        };
        for code in [500, 502, 503, 504, 520, 524] {
            let err = status_err(code, Some(Duration::from_secs(60)));
            assert_eq!(err.retry_hint(), RetryHint::Outage, "{code} should be an outage");
        }
        assert_eq!(status_err(408, None).retry_hint(), RetryHint::Transient);
        assert_eq!(
            status_err(429, Some(Duration::from_secs(5))).retry_hint(),
            RetryHint::RateLimited { retry_after: Some(Duration::from_secs(5)) }
        );
        assert_eq!(
            status_err(429, None).retry_hint(),
            RetryHint::RateLimited { retry_after: None }
        );
        for code in [400, 401, 403, 404, 413, 501, 505, 511] {
            let err = status_err(code, None);
            assert_eq!(err.retry_hint(), RetryHint::Permanent, "{code} should be permanent");
        }
        assert_eq!(Error::InvalidEndpoint(None).retry_hint(), RetryHint::Local);
        assert_eq!(
            Error::ReadBlob(std::io::Error::from(std::io::ErrorKind::NotFound)).retry_hint(),
            RetryHint::Local
        );
    }

    fn client_for(listener: &TcpListener) -> Client {
        client_with_auth(listener, Arc::new(Anonymous))
    }

    fn client_with_auth(listener: &TcpListener, auth: Arc<dyn Auth>) -> Client {
        client_with_auth_and_headers(listener, auth, HeaderMap::new())
    }

    fn client_with_auth_and_headers(
        listener: &TcpListener,
        auth: Arc<dyn Auth>,
        headers: HeaderMap,
    ) -> Client {
        let port = listener.local_addr().unwrap().port();
        Client::new(
            &vt_str::format!("http://127.0.0.1:{port}/projects/test"),
            auth,
            headers,
            &TlsConfig::default(),
        )
        .unwrap()
    }

    /// The `metadata` part of a store request for key `k` and value `v`.
    fn metadata_part_bytes() -> Vec<u8> {
        metadata_part_of(&encode_cbor(&StoreMetadata { key: b"k", value: b"v", blob_id: None }))
    }

    fn metadata_part_of(metadata: &[u8]) -> Vec<u8> {
        [
            b"name=\"metadata\"\r\nContent-Type: application/cbor\r\n\r\n".as_slice(),
            metadata,
            b"\r\n",
        ]
        .concat()
    }

    #[tokio::test]
    async fn fetch_posts_the_keys_as_cbor() {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let client = client_for(&listener);
        let body = exact(vec![cbor_value(vec![
            ("value", ciborium::Value::Bytes(b"v".to_vec())),
            ("blob_id", ciborium::Value::Null),
        ])]);
        let server = std::thread::spawn(move || serve_once(&listener, "HTTP/1.1 200 OK", &body));

        assert_eq!(
            client.fetch(b"k", BOTH).await.unwrap(),
            Some(Fetched::Exact {
                entries: vec![Entry { value: b"v".to_vec(), blob_id: None, class: None }]
            })
        );

        let request = server.join().unwrap();
        assert!(request.starts_with(b"POST /projects/test/fetch HTTP/1.1\r\n"));
        assert!(contains(&request, b"content-type: application/cbor\r\n"));
        let keys = encode_cbor(&FetchRequest { key: b"k", accept: BOTH });
        assert!(request.ends_with(&[b"\r\n\r\n".as_slice(), &keys].concat()));
    }

    #[tokio::test]
    async fn fetch_of_a_missing_entry_is_none() {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let client = client_for(&listener);
        let server = std::thread::spawn(move || {
            serve_once(&listener, "HTTP/1.1 404 Not Found", b"Not found")
        });

        assert_eq!(client.fetch(b"k", BOTH).await.unwrap(), None);
        server.join().unwrap();
    }

    #[tokio::test]
    async fn fetch_ignores_an_incomplete_404_body() {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let client = client_for(&listener);
        // The connection closes before the announced length arrives.
        let server = std::thread::spawn(move || {
            serve_raw_once(&listener, b"HTTP/1.1 404 Not Found\r\ncontent-length: 100\r\n\r\nNot")
        });

        assert_eq!(client.fetch(b"k", BOTH).await.unwrap(), None);
        server.join().unwrap();
    }

    #[tokio::test]
    async fn fetch_fails_on_an_error_status() {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let client = client_for(&listener);
        let server = std::thread::spawn(move || {
            serve_raw_once(
                &listener,
                b"HTTP/1.1 503 Service Unavailable\r\nretry-after: 60\r\nconnection: close\r\ncontent-length: 9\r\n\r\ntry later",
            )
        });

        let error = client.fetch(b"k", BOTH).await.unwrap_err();
        assert!(
            matches!(
                error,
                Error::Status {
                    status: StatusCode::SERVICE_UNAVAILABLE,
                    retry_after: Some(delay),
                    ..
                } if delay == Duration::from_secs(60)
            ),
            "{error:?}"
        );
        assert_eq!(error.to_string(), "HTTP status 503");
        assert_eq!(std::error::Error::source(&error).unwrap().to_string(), "try later");
        server.join().unwrap();
    }

    /// A response with `status_line`, the header lines `headers`, and no
    /// body.
    fn head_only(status_line: &str, headers: &str) -> Vec<u8> {
        vt_str::format!("{status_line}\r\n{headers}connection: close\r\ncontent-length: 0\r\n\r\n")
            .as_bytes()
            .to_vec()
    }

    /// A server that predates the protocol header answers without it: a
    /// missing key, entries, and a store.
    #[tokio::test]
    async fn an_answer_without_the_protocol_header_is_from_a_version_1_server() {
        let body = exact(vec![cbor_value(vec![
            ("value", ciborium::Value::Bytes(b"v".to_vec())),
            ("blob_id", ciborium::Value::Null),
        ])]);
        for answer in ["missing key", "entries", "store"] {
            let listener = TcpListener::bind("127.0.0.1:0").unwrap();
            let client = client_for(&listener);
            assert_eq!(client.server_protocol(), None, "{answer}");
            let body = body.clone();
            let server = std::thread::spawn(move || match answer {
                "missing key" => serve_once(&listener, "HTTP/1.1 404 Not Found", b"Not found"),
                "entries" => serve_once(&listener, "HTTP/1.1 200 OK", &body),
                _ => serve_once(&listener, "HTTP/1.1 200 OK", b""),
            });
            if answer == "store" {
                client.store(b"k", b"v", StoreBlob::None).await.unwrap();
            } else {
                client.fetch(b"k", BOTH).await.unwrap();
            }
            server.join().unwrap();
            assert_eq!(client.server_protocol(), Some(1), "{answer}");
        }
    }

    #[tokio::test]
    async fn the_protocol_header_states_the_servers_version() {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let client = client_for(&listener);
        let server = std::thread::spawn(move || {
            serve_raw_once(
                &listener,
                &head_only("HTTP/1.1 404 Not Found", "VP-Remote-Cache-Protocol: 2\r\n"),
            );
            // The server states its version on a rejected store too.
            serve_raw_once(
                &listener,
                &head_only("HTTP/1.1 403 Forbidden", "vp-remote-cache-protocol: 3\r\n"),
            );
        });

        assert_eq!(client.fetch(b"k", BOTH).await.unwrap(), None);
        assert_eq!(client.server_protocol(), Some(2));
        client.store(b"k", b"v", StoreBlob::None).await.unwrap_err();
        // The oldest version the answers stated stands.
        assert_eq!(client.server_protocol(), Some(2));
        server.join().unwrap();
    }

    /// A proxy in front of the server can answer with an error of its own,
    /// which says nothing about the server behind it.
    #[tokio::test]
    async fn an_error_without_the_protocol_header_says_nothing_about_the_server() {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let client = client_for(&listener);
        let server = std::thread::spawn(move || {
            serve_once(&listener, "HTTP/1.1 503 Service Unavailable", b"try later");
            serve_once(&listener, "HTTP/1.1 403 Forbidden", b"");
            serve_once(&listener, "HTTP/1.1 404 Not Found", b"");
        });

        client.fetch(b"k", BOTH).await.unwrap_err();
        client.store(b"k", b"v", StoreBlob::None).await.unwrap_err();
        // The protocol has no `404` answer to a store.
        client.store(b"k", b"v", StoreBlob::None).await.unwrap_err();
        assert_eq!(client.server_protocol(), None);
        server.join().unwrap();
    }

    /// A version that isn't a positive integer counts as none.
    #[tokio::test]
    async fn a_malformed_protocol_header_counts_as_missing() {
        for value in ["0", "v2", ""] {
            let listener = TcpListener::bind("127.0.0.1:0").unwrap();
            let client = client_for(&listener);
            let header = vt_str::format!("vp-remote-cache-protocol: {value}\r\n");
            let server = std::thread::spawn(move || {
                serve_raw_once(&listener, &head_only("HTTP/1.1 404 Not Found", &header));
            });

            assert_eq!(client.fetch(b"k", BOTH).await.unwrap(), None);
            assert_eq!(client.server_protocol(), Some(1), "{value:?}");
            server.join().unwrap();
        }
    }

    /// The body of `request`, which follows its headers.
    fn body_of(request: &[u8]) -> &[u8] {
        let end = request.windows(4).position(|window| window == b"\r\n\r\n").unwrap();
        &request[end + 4..]
    }

    fn entry_of(value: &[u8], class: Option<&str>) -> ciborium::Value {
        let mut fields = vec![
            ("value", ciborium::Value::Bytes(value.to_vec())),
            ("blob_id", ciborium::Value::Null),
        ];
        if let Some(class) = class {
            fields.push(("class", class.into()));
        }
        cbor_value(fields)
    }

    /// A 200 response with `body` that states protocol version 2.
    fn version_2_response(body: &[u8]) -> Vec<u8> {
        let head = vt_str::format!(
            "HTTP/1.1 200 OK\r\nvp-remote-cache-protocol: 2\r\nconnection: close\r\ncontent-length: {}\r\n\r\n",
            body.len()
        );
        [head.as_bytes(), body].concat()
    }

    /// A version 1 server answers a request with a field it doesn't know, or
    /// without `secondary_key`, with 400. The client sends it again in
    /// version 1's shape, and keeps that shape once the server answered it.
    #[tokio::test]
    async fn a_fetch_that_a_version_1_server_refuses_is_sent_again_in_its_shape() {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let client = client_for(&listener);
        let body = exact(vec![entry_of(b"v", None)]);
        let server = std::thread::spawn(move || {
            let refused = serve_once(&listener, "HTTP/1.1 400 Bad Request", b"Invalid CBOR body");
            let repeated = serve_once(&listener, "HTTP/1.1 200 OK", &body);
            let next = serve_once(&listener, "HTTP/1.1 404 Not Found", b"Not found");
            assert!(no_request_waiting(&listener));
            (refused, repeated, next)
        });

        assert_eq!(
            client.fetch(b"k", BOTH).await.unwrap(),
            Some(Fetched::Exact {
                entries: vec![Entry { value: b"v".to_vec(), blob_id: None, class: None }]
            })
        );
        assert_eq!(client.server_protocol(), Some(1));
        assert_eq!(client.fetch(b"k", BOTH).await.unwrap(), None);

        let (refused, repeated, next) = server.join().unwrap();
        let version_1 = encode_cbor(&FetchRequestVersion1 { key: b"k", secondary_key: b"" });
        assert_eq!(body_of(&refused), encode_cbor(&FetchRequest { key: b"k", accept: BOTH }));
        assert_eq!(body_of(&repeated), version_1);
        assert_eq!(body_of(&next), version_1);
    }

    #[tokio::test]
    async fn a_store_that_a_version_1_server_refuses_is_sent_again_in_its_shape() {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let client = client_for(&listener);
        let server = std::thread::spawn(move || {
            let refused = serve_once(&listener, "HTTP/1.1 400 Bad Request", b"Invalid metadata");
            let repeated = serve_once(&listener, "HTTP/1.1 200 OK", b"");
            assert!(no_request_waiting(&listener));
            (refused, repeated)
        });

        client.store(b"k", b"v", StoreBlob::None).await.unwrap();
        assert_eq!(client.server_protocol(), Some(1));

        let (refused, repeated) = server.join().unwrap();
        assert!(contains(&refused, &metadata_part_bytes()));
        let version_1 = StoreMetadataVersion1 { key: b"k", secondary_key: b"", value: b"v" };
        assert!(contains(&repeated, &metadata_part_of(&encode_cbor(&version_1))));
    }

    /// A server that states its version refused the request for another
    /// reason than its shape.
    #[tokio::test]
    async fn a_400_that_states_a_version_is_not_sent_again() {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let client = client_for(&listener);
        let server = std::thread::spawn(move || {
            serve_raw_once(
                &listener,
                &head_only("HTTP/1.1 400 Bad Request", "vp-remote-cache-protocol: 2\r\n"),
            );
            serve_raw_once(
                &listener,
                &head_only("HTTP/1.1 400 Bad Request", "vp-remote-cache-protocol: 2\r\n"),
            );
            assert!(no_request_waiting(&listener));
        });

        let error = client.fetch(b"k", BOTH).await.unwrap_err();
        assert!(matches!(error, Error::Status { status: StatusCode::BAD_REQUEST, .. }));
        let error = client.store(b"k", b"v", StoreBlob::None).await.unwrap_err();
        assert!(matches!(error, Error::Status { status: StatusCode::BAD_REQUEST, .. }));
        server.join().unwrap();
    }

    /// The entries come back by partition in the order the fetch names them,
    /// whatever order the server sent, and in the server's order within one
    /// name. An entry of a partition the fetch didn't name is dropped, and so
    /// is one whose partition a version 2 server left out.
    #[tokio::test]
    async fn a_fetch_returns_the_entries_of_the_partitions_it_names() {
        let entries = exact(vec![
            entry_of(b"other", Some("shared:other")),
            entry_of(b"unstated", None),
            entry_of(b"queue", Some("queue:c1")),
            entry_of(b"feature", Some("shared:feature")),
            entry_of(b"protected", Some("protected")),
        ]);
        let entry = |value: &[u8], class| Entry {
            value: value.to_vec(),
            blob_id: None,
            class: Some(class),
        };
        let protected = Accept::Partition(Partition::Protected);
        for (accept, expected) in [
            (
                vec![protected.clone(), Accept::Partition(shared("feature"))],
                vec![
                    entry(b"protected", Partition::Protected),
                    entry(b"feature", shared("feature")),
                ],
            ),
            (
                vec![protected.clone(), Accept::Partition(queue("c1")), Accept::AnyShared],
                vec![
                    entry(b"protected", Partition::Protected),
                    entry(b"queue", queue("c1")),
                    entry(b"other", shared("other")),
                    entry(b"feature", shared("feature")),
                ],
            ),
            // A name before `shared:*` puts its partition's entries first.
            (
                vec![Accept::Partition(shared("feature")), Accept::AnyShared],
                vec![entry(b"feature", shared("feature")), entry(b"other", shared("other"))],
            ),
            (
                vec![protected.clone(), Accept::Partition(queue("c2"))],
                vec![entry(b"protected", Partition::Protected)],
            ),
        ] {
            let listener = TcpListener::bind("127.0.0.1:0").unwrap();
            let client = client_for(&listener);
            let response = version_2_response(&entries);
            let server = std::thread::spawn(move || serve_raw_once(&listener, &response));
            assert_eq!(
                client.fetch(b"k", &accept).await.unwrap(),
                Some(Fetched::Exact { entries: expected })
            );
            server.join().unwrap();
        }

        // Nothing is left of a response that holds only what the fetch
        // doesn't accept.
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let client = client_for(&listener);
        let response =
            version_2_response(&exact(vec![entry_of(b"shared", Some("shared:feature"))]));
        let server = std::thread::spawn(move || serve_raw_once(&listener, &response));
        assert_eq!(client.fetch(b"k", &[protected]).await.unwrap(), None);
        server.join().unwrap();
    }

    /// The fetches that start with the first wait for it to end, so a run's
    /// first burst opens one connection and learns the server's version
    /// once.
    #[tokio::test]
    async fn the_first_fetch_goes_alone() {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let client = client_for(&listener);
        let (received, first_received) = tokio::sync::oneshot::channel();
        let (checked, check) = std::sync::mpsc::channel::<()>();
        let server = std::thread::spawn(move || {
            let (mut stream, _) = listener.accept().unwrap();
            read_request(&mut stream).unwrap();
            received.send(()).unwrap();
            // The test lets the other fetches run before it asks.
            check.recv().unwrap();
            let alone = no_request_waiting(&listener);
            std::io::Write::write_all(
                &mut stream,
                b"HTTP/1.1 404 Not Found\r\nconnection: close\r\ncontent-length: 0\r\n\r\n",
            )
            .unwrap();
            drop(stream);
            for _ in 0..2 {
                serve_once(&listener, "HTTP/1.1 404 Not Found", b"");
            }
            alone
        });

        let fetches = async {
            tokio::join!(
                client.fetch(b"a", BOTH),
                client.fetch(b"b", BOTH),
                client.fetch(b"c", BOTH)
            )
        };
        let release = async {
            first_received.await.unwrap();
            // Fetches that didn't wait would connect while this yields.
            for _ in 0..100 {
                tokio::task::yield_now().await;
            }
            checked.send(()).unwrap();
        };
        let ((first, second, third), ()) = tokio::join!(fetches, release);
        assert_eq!((first.unwrap(), second.unwrap(), third.unwrap()), (None, None, None));
        assert!(server.join().unwrap(), "a fetch didn't wait for the first");
    }

    async fn read_to_end(mut download: Download) -> Result<Vec<u8>, Error> {
        let mut blob = Vec::new();
        while let Some(chunk) = download.chunk().await? {
            blob.extend_from_slice(&chunk);
        }
        Ok(blob)
    }

    #[tokio::test]
    async fn download_streams_the_blob() {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let client = client_for(&listener);
        let server =
            std::thread::spawn(move || serve_once(&listener, "HTTP/1.1 200 OK", b"archive bytes"));

        let download = client.download("7").await.unwrap();
        assert_eq!(read_to_end(download).await.unwrap(), b"archive bytes");

        let request = server.join().unwrap();
        assert!(request.starts_with(b"GET /projects/test/blob/7 HTTP/1.1\r\n"));
    }

    #[tokio::test]
    async fn download_of_a_missing_blob_fails() {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let client = client_for(&listener);
        let server = std::thread::spawn(move || {
            serve_once(&listener, "HTTP/1.1 404 Not Found", b"Blob not found")
        });

        let error = client.download("7").await.unwrap_err();
        assert_eq!(error.to_string(), "HTTP status 404");
        server.join().unwrap();
    }

    #[tokio::test]
    async fn incomplete_download_is_a_network_error() {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let client = client_for(&listener);
        // The connection closes before the announced length arrives.
        let server = std::thread::spawn(move || {
            serve_raw_once(&listener, b"HTTP/1.1 200 OK\r\ncontent-length: 100\r\n\r\npartial")
        });

        let download = client.download("7").await.unwrap();
        let error = read_to_end(download).await.unwrap_err();
        assert!(matches!(error, Error::Network(_)), "{error:?}");
        server.join().unwrap();
    }

    #[tokio::test]
    async fn store_posts_metadata_and_blob_parts() {
        let dir = tempfile::tempdir().unwrap();
        let blob = AbsolutePathBuf::new(dir.path().join("archive.tar.zst")).unwrap();
        std::fs::write(blob.as_path(), b"archive bytes").unwrap();
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let client = client_for(&listener);
        let server = std::thread::spawn(move || {
            serve_once(&listener, "HTTP/1.1 500 Internal Server Error", b"storage failed\n")
        });

        let err = client.store(b"k", b"v", StoreBlob::File(&blob)).await.unwrap_err();
        assert!(matches!(err, Error::Status { status: StatusCode::INTERNAL_SERVER_ERROR, .. }));
        assert_eq!(err.to_string(), "HTTP status 500");
        assert_eq!(std::error::Error::source(&err).unwrap().to_string(), "storage failed");

        let request = server.join().unwrap();
        let blob_part =
            b"name=\"blob\"\r\nContent-Type: application/octet-stream\r\n\r\narchive bytes\r\n";
        assert!(request.starts_with(b"POST /projects/test/store HTTP/1.1\r\n"));
        assert!(contains(&request, b"content-type: multipart/form-data; boundary="));
        assert!(contains(&request, &metadata_part_bytes()));
        assert!(contains(&request, blob_part));
    }

    #[tokio::test]
    async fn store_without_a_blob_sends_only_metadata() {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let client = client_for(&listener);
        // `0xff` can't start a CBOR item, so this body doesn't decode.
        let server =
            std::thread::spawn(move || serve_once(&listener, "HTTP/1.1 200 OK", b"\xffnot cbor"));

        client.store(b"k", b"v", StoreBlob::None).await.unwrap();

        let request = server.join().unwrap();
        assert!(request.starts_with(b"POST /projects/test/store HTTP/1.1\r\n"));
        assert!(contains(&request, &metadata_part_bytes()));
        assert!(!contains(&request, b"name=\"blob\""));
    }

    /// A store that shares a blob names the blob in its metadata and uploads
    /// nothing.
    #[tokio::test]
    async fn store_that_shares_a_blob_names_it_and_uploads_nothing() {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let client = client_for(&listener);
        let server = std::thread::spawn(move || serve_once(&listener, "HTTP/1.1 200 OK", b""));

        client.store(b"k", b"v", StoreBlob::Shared("b1")).await.unwrap();

        let request = server.join().unwrap();
        let metadata = StoreMetadata { key: b"k", value: b"v", blob_id: Some("b1") };
        assert!(contains(&request, &metadata_part_of(&encode_cbor(&metadata))));
        assert!(!contains(&request, b"name=\"blob\""));
    }

    /// A version 1 server knows no shared blob. It would keep the entry
    /// without one, so the store it refuses isn't sent again in its shape.
    #[tokio::test]
    async fn a_refused_store_that_shares_a_blob_is_not_sent_again() {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let client = client_for(&listener);
        let server = std::thread::spawn(move || {
            let refused = serve_once(&listener, "HTTP/1.1 400 Bad Request", b"Invalid metadata");
            assert!(no_request_waiting(&listener));
            refused
        });

        let error = client.store(b"k", b"v", StoreBlob::Shared("b1")).await.unwrap_err();
        assert!(
            matches!(error, Error::Status { status: StatusCode::BAD_REQUEST, .. }),
            "{error:?}"
        );
        server.join().unwrap();
    }

    #[tokio::test]
    async fn store_does_not_follow_redirects() {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let client = client_for(&listener);
        let server = std::thread::spawn(move || {
            serve_raw_once(
                &listener,
                b"HTTP/1.1 302 Found\r\nlocation: /login\r\ncontent-length: 0\r\n\r\n",
            )
        });

        let error = client.store(b"k", b"v", StoreBlob::None).await.unwrap_err();
        assert!(
            matches!(error, Error::Status { status: StatusCode::FOUND, message: None, .. }),
            "{error:?}"
        );
        server.join().unwrap();
    }

    /// Adds an `x-operation` header that names the request's operation.
    #[derive(Debug)]
    struct NamesOperation;

    impl Auth for NamesOperation {
        fn headers<'a>(&'a self, operation: Operation, _: &'a reqwest::Client) -> AuthHeaders<'a> {
            let name = match operation {
                Operation::Fetch => "fetch",
                Operation::Download => "download",
                Operation::Store => "store",
            };
            let headers = HeaderMap::from_iter([(
                HeaderName::from_static("x-operation"),
                HeaderValue::from_static(name),
            )]);
            Box::pin(std::future::ready(Ok(headers)))
        }
    }

    /// Run `send` with a client whose requests carry the headers from `auth`,
    /// and return the request it sent. The server responds with 404.
    async fn request_with_auth<F: Future<Output = ()>>(
        auth: Arc<dyn Auth>,
        send: impl FnOnce(Client) -> F,
    ) -> Vec<u8> {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let client = client_with_auth(&listener, auth);
        let server =
            std::thread::spawn(move || serve_once(&listener, "HTTP/1.1 404 Not Found", b""));
        send(client).await;
        server.join().unwrap()
    }

    #[tokio::test]
    async fn each_request_carries_the_auth_headers_for_its_operation() {
        let auth: Arc<dyn Auth> = Arc::new(NamesOperation);
        let fetch = request_with_auth(Arc::clone(&auth), |client| async move {
            assert_eq!(client.fetch(b"k", BOTH).await.unwrap(), None);
        })
        .await;
        assert!(contains(&fetch, b"x-operation: fetch\r\n"));

        let download = request_with_auth(Arc::clone(&auth), |client| async move {
            client.download("7").await.unwrap_err();
        })
        .await;
        assert!(contains(&download, b"x-operation: download\r\n"));

        let store = request_with_auth(auth, |client| async move {
            client.store(b"k", b"v", StoreBlob::None).await.unwrap_err();
        })
        .await;
        assert!(contains(&store, b"x-operation: store\r\n"));
    }

    /// Fails to supply credentials for every request.
    #[derive(Debug)]
    struct Unavailable;

    impl Auth for Unavailable {
        fn headers<'a>(&'a self, _: Operation, _: &'a reqwest::Client) -> AuthHeaders<'a> {
            let error: AuthError = Arc::new(std::io::Error::other("no credentials"));
            Box::pin(std::future::ready(Err(error)))
        }
    }

    #[tokio::test]
    async fn requests_without_credentials_are_not_sent() {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let client = client_with_auth(&listener, Arc::new(Unavailable));

        let errors = [
            client.fetch(b"k", BOTH).await.unwrap_err(),
            client.download("7").await.unwrap_err(),
            client.store(b"k", b"v", StoreBlob::None).await.unwrap_err(),
        ];
        for error in errors {
            assert!(matches!(error, Error::Auth(_)), "{error:?}");
            assert_eq!(error.to_string(), "failed to authenticate");
            assert_eq!(std::error::Error::source(&error).unwrap().to_string(), "no credentials");
        }
        assert!(no_request_waiting(&listener));
    }

    /// Accept one connection and return the TLS record it starts with, which
    /// is the `ClientHello`, then close the connection without responding.
    fn read_client_hello(listener: &TcpListener) -> Vec<u8> {
        let (mut stream, _) = listener.accept().unwrap();
        let mut record = vec![0; 5];
        stream.read_exact(&mut record).unwrap();
        assert_eq!(record[0], 0x16, "not a TLS handshake record");
        let length = usize::from(u16::from_be_bytes([record[3], record[4]]));
        record.resize(5 + length, 0);
        stream.read_exact(&mut record[5..]).unwrap();
        record
    }

    /// A client for an HTTPS endpoint on `listener`'s port, which verifies
    /// certificates as `tls` configures.
    fn https_client(listener: &TcpListener, tls: &TlsConfig) -> Client {
        let port = listener.local_addr().unwrap().port();
        Client::new(
            &vt_str::format!("https://127.0.0.1:{port}/projects/test"),
            Arc::new(Anonymous),
            HeaderMap::new(),
            tls,
        )
        .unwrap()
    }

    /// The `ClientHello` record that a fetch from an HTTPS endpoint starts
    /// its connection with.
    async fn client_hello_of_a_fetch() -> Vec<u8> {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let client = https_client(&listener, &TlsConfig::default());
        let server = std::thread::spawn(move || read_client_hello(&listener));

        let error = client.fetch(b"k", BOTH).await.unwrap_err();
        assert!(matches!(error, Error::Network(_)), "{error:?}");
        server.join().unwrap()
    }

    /// The ALPN extension of a fetch's `ClientHello` offers HTTP/2, and
    /// HTTP/1.1 for servers without it.
    #[tokio::test]
    async fn fetch_offers_http2_and_http1_over_tls() {
        let client_hello = client_hello_of_a_fetch().await;
        assert!(contains(&client_hello, b"\x02h2"));
        assert!(contains(&client_hello, b"\x08http/1.1"));
    }

    /// Stores and downloads carry large bodies, and each gets its own
    /// HTTP/1.1 connection: their `ClientHello` must not offer HTTP/2.
    #[tokio::test]
    async fn store_and_download_use_http1_only_over_tls() {
        for download in [false, true] {
            let listener = TcpListener::bind("127.0.0.1:0").unwrap();
            let client = https_client(&listener, &TlsConfig::default());
            let server = std::thread::spawn(move || read_client_hello(&listener));

            let error = if download {
                client.download("blob").await.map(|_| ()).unwrap_err()
            } else {
                client.store(b"k", b"v", StoreBlob::None).await.unwrap_err()
            };
            assert!(matches!(error, Error::Network(_)), "{error:?}");
            let client_hello = server.join().unwrap();
            assert!(contains(&client_hello, b"\x08http/1.1"));
            assert!(!contains(&client_hello, b"\x02h2"));
        }
    }

    /// A fetch from a server that offers HTTP/2 starts an HTTP/2 connection.
    #[tokio::test]
    async fn fetch_uses_http2_where_the_server_offers_it() {
        /// What an HTTP/2 client sends first.
        const PREFACE: &[u8] = b"PRI * HTTP/2.0\r\n\r\nSM\r\n\r\n";

        let ca = TestCa::new("vp test root");
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let tls =
            TlsConfig { roots: TlsRoots::Only(vec![ca.certificate()]), ..TlsConfig::default() };
        let client = https_client(&listener, &tls);
        let mut config = (*ca.server_config()).clone();
        config.alpn_protocols = vec![b"h2".to_vec()];
        // The server reads the start of the connection and closes it.
        let server = std::thread::spawn(move || {
            let (stream, _) = listener.accept().unwrap();
            let connection = rustls::ServerConnection::new(Arc::new(config)).unwrap();
            let mut tls = rustls::StreamOwned::new(connection, stream);
            let mut preface = vec![0; PREFACE.len()];
            tls.read_exact(&mut preface).unwrap();
            (tls.conn.alpn_protocol().map(<[u8]>::to_vec), preface)
        });

        let error = client.fetch(b"k", BOTH).await.unwrap_err();
        assert!(matches!(error, Error::Network(_)), "{error:?}");
        let (protocol, preface) = server.join().unwrap();
        assert_eq!(protocol.as_deref(), Some(b"h2".as_slice()));
        assert_eq!(preface, PREFACE);
    }

    /// A server whose certificate has an ECDSA P-521 key, such as a
    /// TLS-intercepting proxy, can sign a TLS 1.3 handshake only with
    /// `ecdsa_secp521r1_sha512`. It fails the handshake when the client
    /// doesn't offer that scheme.
    #[cfg(not(windows))]
    #[tokio::test]
    async fn offers_handshake_signatures_from_ecdsa_p521_keys() {
        let accepted = parse_client_hello(&client_hello_of_a_fetch().await);
        let client_hello = accepted.client_hello();
        let schemes = client_hello.signature_schemes();
        assert!(schemes.contains(&rustls::SignatureScheme::ECDSA_NISTP521_SHA512), "{schemes:?}");
    }

    /// The other HTTP clients of vp offer the key exchange groups of ring. In
    /// a vp process, the first of them to install its crypto provider sets
    /// the groups for all, so the remote cache must offer the same ones.
    #[cfg(not(windows))]
    #[tokio::test]
    async fn offers_the_key_exchange_groups_of_ring() {
        use rustls::NamedGroup;

        let accepted = parse_client_hello(&client_hello_of_a_fetch().await);
        assert_eq!(
            accepted.client_hello().named_groups(),
            Some([NamedGroup::X25519, NamedGroup::secp256r1, NamedGroup::secp384r1].as_slice())
        );
    }

    #[cfg(not(windows))]
    fn parse_client_hello(record: &[u8]) -> rustls::server::Accepted {
        let mut acceptor = rustls::server::Acceptor::default();
        acceptor.read_tls(&mut &record[..]).unwrap();
        acceptor.accept().unwrap().expect("a complete ClientHello")
    }

    /// Fetch from a local HTTPS server whose certificate `ca` signs, with a
    /// client that verifies certificates as `tls` configures. Returns the
    /// result of the fetch and whether the server received the request.
    async fn fetch_over_tls(
        ca: &TestCa,
        tls: &TlsConfig,
    ) -> (Result<Option<Fetched>, Error>, bool) {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let client = https_client(&listener, tls);
        let config = ca.server_config();
        let server = std::thread::spawn(move || {
            serve_tls_once(&listener, config, "HTTP/1.1 404 Not Found").is_some()
        });

        let fetched = client.fetch(b"k", BOTH).await;
        (fetched, server.join().unwrap())
    }

    #[tokio::test]
    async fn trusts_a_certificate_from_a_given_root() {
        let ca = TestCa::new("vp test root");

        for roots in [
            TlsRoots::System { extra: vec![ca.certificate()] },
            TlsRoots::Only(vec![ca.certificate()]),
        ] {
            let tls = TlsConfig { roots, ..TlsConfig::default() };
            let (fetched, served) = fetch_over_tls(&ca, &tls).await;
            assert!(matches!(fetched, Ok(None)), "{tls:?}: {fetched:?}");
            assert!(served);
        }
    }

    #[tokio::test]
    async fn rejects_a_certificate_from_an_untrusted_ca() {
        let ca = TestCa::new("vp test root");
        let other = TestCa::new("vp test other root");

        for roots in [
            TlsRoots::default(),
            TlsRoots::System { extra: vec![other.certificate()] },
            TlsRoots::Only(Vec::new()),
            TlsRoots::Only(vec![other.certificate()]),
        ] {
            let tls = TlsConfig { roots, ..TlsConfig::default() };
            let (fetched, served) = fetch_over_tls(&ca, &tls).await;
            assert!(matches!(fetched, Err(Error::Network(_))), "{tls:?}: {fetched:?}");
            assert!(!served);
        }
    }

    /// `TlsRoots::Only` leaves out a root that the system store trusts. The
    /// tests above cannot tell `Only` from `System`: the system store has none
    /// of their fresh CAs either way.
    ///
    /// Runs on Linux, in a child process whose `SSL_CERT_FILE` names a bundle
    /// with the server's CA: there the variable replaces the system store.
    /// macOS and Windows verify through the OS, which gives a process no way
    /// to swap its trust store.
    #[cfg(target_os = "linux")]
    #[test]
    fn only_roots_leave_out_the_system_store() {
        let dir = tempfile::tempdir().unwrap();
        let mut command = vt_subprocess_test::command_for_fn!((), |()| {
            let system = TestCa::new("vp test system root");
            let other = TestCa::new("vp test other root");
            std::fs::write(std::env::var_os("SSL_CERT_FILE").unwrap(), system.pem()).unwrap();

            let runtime =
                tokio::runtime::Builder::new_current_thread().enable_all().build().unwrap();
            runtime.block_on(async {
                for roots in [TlsRoots::default(), TlsRoots::Only(vec![system.certificate()])] {
                    let tls = TlsConfig { roots, ..TlsConfig::default() };
                    let (fetched, served) = fetch_over_tls(&system, &tls).await;
                    assert!(matches!(fetched, Ok(None)), "{tls:?}: {fetched:?}");
                    assert!(served);
                }
                for roots in [TlsRoots::Only(vec![other.certificate()]), TlsRoots::Only(Vec::new())]
                {
                    let tls = TlsConfig { roots, ..TlsConfig::default() };
                    let (fetched, served) = fetch_over_tls(&system, &tls).await;
                    assert!(matches!(fetched, Err(Error::Network(_))), "{tls:?}: {fetched:?}");
                    assert!(!served);
                }
            });
        });
        command.envs.insert("SSL_CERT_FILE".into(), dir.path().join("system-roots.pem").into());
        // A directory here would add roots to the bundle.
        command.envs.remove(std::ffi::OsStr::new("SSL_CERT_DIR"));

        assert!(std::process::Command::from(command).status().unwrap().success());
    }

    #[tokio::test]
    async fn accepts_any_certificate_when_told_to() {
        let ca = TestCa::new("vp test root");
        for roots in [TlsRoots::default(), TlsRoots::Only(Vec::new())] {
            let tls = TlsConfig { roots, danger_accept_invalid_certs: true };

            let (fetched, served) = fetch_over_tls(&ca, &tls).await;
            assert!(matches!(fetched, Ok(None)), "{fetched:?}");
            assert!(served);
        }
    }

    #[tokio::test]
    async fn network_errors_leave_out_the_url() {
        let endpoint = "http://user:password@127.0.0.1:0/projects/test?token=secret";
        let client =
            Client::new(endpoint, Arc::new(Anonymous), HeaderMap::new(), &TlsConfig::default())
                .unwrap();

        let error = client.fetch(b"k", BOTH).await.unwrap_err();
        assert!(matches!(error, Error::Network(_)), "{error:?}");
        let messages =
            std::iter::successors(Some(&error as &dyn std::error::Error), |err| err.source())
                .map(|err| vt_str::format!("{err}"));
        for text in messages.chain([vt_str::format!("{error:?}")]) {
            assert!(!text.contains("password") && !text.contains("secret"), "{text}");
        }
    }

    #[test]
    fn rejects_blocked_custom_headers_as_local_error() {
        for blocked in BLOCKED_HEADER_NAMES {
            let mut headers = HeaderMap::new();
            headers.insert(
                HeaderName::from_bytes(blocked.as_bytes()).unwrap(),
                HeaderValue::from_static("value"),
            );
            let error = Client::new(
                "http://127.0.0.1:1/projects/test",
                Arc::new(Anonymous),
                headers,
                &TlsConfig::default(),
            )
            .unwrap_err();
            assert!(
                matches!(&error, Error::InvalidHeader(name) if name.as_str() == *blocked),
                "{blocked}: {error:?}"
            );
            assert_eq!(error.retry_hint(), RetryHint::Local);
        }
    }

    #[tokio::test]
    async fn custom_headers_arrive_on_all_operations_and_are_redacted_in_debug() {
        let mut headers = HeaderMap::new();
        headers.insert(
            HeaderName::from_static("cf-access-client-id"),
            HeaderValue::from_static("client-id-value"),
        );
        headers.insert(
            HeaderName::from_static("cf-access-client-secret"),
            HeaderValue::from_static("super-secret-value"),
        );

        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let client = client_with_auth_and_headers(&listener, Arc::new(Anonymous), headers);

        let debug = vt_str::format!("{client:?}");
        assert!(
            !debug.contains("client-id-value") && !debug.contains("super-secret-value"),
            "{debug}"
        );

        let server = std::thread::spawn(move || {
            [
                serve_once(&listener, "HTTP/1.1 404 Not Found", b""),
                serve_once(&listener, "HTTP/1.1 404 Not Found", b""),
                serve_once(&listener, "HTTP/1.1 200 OK", b""),
            ]
        });

        assert_eq!(client.fetch(b"k", BOTH).await.unwrap(), None);
        client.download("7").await.unwrap_err();
        client.store(b"k", b"v", StoreBlob::None).await.unwrap();

        for request in server.join().unwrap() {
            assert!(contains(&request, b"cf-access-client-id: client-id-value\r\n"));
            assert!(contains(&request, b"cf-access-client-secret: super-secret-value\r\n"));
        }
    }

    /// A server can tell this client's version from any request, a blob
    /// download included, and from a request in version 1's shape.
    #[tokio::test]
    async fn every_request_states_the_client_protocol_version() {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let client = client_for(&listener);
        let server = std::thread::spawn(move || {
            [
                serve_once(&listener, "HTTP/1.1 400 Bad Request", b"Invalid request"),
                serve_once(&listener, "HTTP/1.1 404 Not Found", b""),
                serve_once(&listener, "HTTP/1.1 404 Not Found", b""),
                serve_once(&listener, "HTTP/1.1 200 OK", b""),
            ]
        });

        assert_eq!(client.fetch(b"k", BOTH).await.unwrap(), None);
        client.download("7").await.unwrap_err();
        client.store(b"k", b"v", StoreBlob::None).await.unwrap();

        let requests = server.join().unwrap();
        assert!(contains(&requests[1], b"secondary_key"), "the fallback request");
        for request in requests {
            assert!(contains(&request, b"vp-remote-cache-protocol: 2\r\n"));
        }
    }

    #[tokio::test]
    async fn custom_headers_are_not_sent_on_github_oidc_token_requests() {
        use std::time::SystemTime;

        use base64::{Engine as _, engine::general_purpose::URL_SAFE_NO_PAD};

        use crate::auth::GithubOidc;

        let token_listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let cache_listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let request_url = vt_str::format!(
            "http://{}/token?api-version=2.0",
            token_listener.local_addr().unwrap()
        );
        let endpoint =
            vt_str::format!("http://{}/projects/test", cache_listener.local_addr().unwrap());

        let mut headers = HeaderMap::new();
        headers.insert(
            HeaderName::from_static("cf-access-client-id"),
            HeaderValue::from_static("cf-id"),
        );
        headers.insert(
            HeaderName::from_static("cf-access-client-secret"),
            HeaderValue::from_static("cf-secret"),
        );

        let auth = Arc::new(GithubOidc::new(&request_url, "request-token", &endpoint));
        let client = Client::new(&endpoint, auth, headers, &TlsConfig::default()).unwrap();

        let exp = (SystemTime::now() + Duration::from_secs(300))
            .duration_since(SystemTime::UNIX_EPOCH)
            .unwrap()
            .as_secs();
        let payload = URL_SAFE_NO_PAD.encode(vt_str::format!("{{\"exp\":{exp}}}").as_bytes());
        let jwt = vt_str::format!("eyJhbGciOiJSUzI1NiJ9.{payload}.sig");
        let token_body = vt_str::format!("{{\"count\":1,\"value\":\"{jwt}\"}}").as_bytes().to_vec();

        let token_server =
            std::thread::spawn(move || serve_once(&token_listener, "HTTP/1.1 200 OK", &token_body));
        let cache_server =
            std::thread::spawn(move || serve_once(&cache_listener, "HTTP/1.1 200 OK", b""));

        client.store(b"k", b"v", StoreBlob::None).await.unwrap();

        let token_request = token_server.join().unwrap();
        assert!(!contains(&token_request, b"cf-access-client-id"));
        assert!(!contains(&token_request, b"cf-access-client-secret"));
        assert!(contains(&token_request, b"authorization: Bearer request-token\r\n"));

        let store_request = cache_server.join().unwrap();
        assert!(contains(&store_request, b"cf-access-client-id: cf-id\r\n"));
        assert!(contains(&store_request, b"cf-access-client-secret: cf-secret\r\n"));
        let expected_auth = vt_str::format!("authorization: Bearer {jwt}\r\n");
        assert!(contains(&store_request, expected_auth.as_bytes()));
    }

    #[derive(Debug)]
    struct MultiValueAuth;

    impl Auth for MultiValueAuth {
        fn headers<'a>(&'a self, _: Operation, _: &'a reqwest::Client) -> AuthHeaders<'a> {
            let mut headers = HeaderMap::new();
            headers.append(HeaderName::from_static("x-auth"), HeaderValue::from_static("first"));
            headers.append(HeaderName::from_static("x-auth"), HeaderValue::from_static("second"));
            Box::pin(std::future::ready(Ok(headers)))
        }
    }

    #[tokio::test]
    async fn auth_headers_replace_same_named_custom_headers_and_preserve_multi_values() {
        let mut custom = HeaderMap::new();
        custom.insert(HeaderName::from_static("x-auth"), HeaderValue::from_static("custom-old"));
        custom.insert(HeaderName::from_static("x-keep"), HeaderValue::from_static("kept"));

        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let client = client_with_auth_and_headers(&listener, Arc::new(MultiValueAuth), custom);
        let server =
            std::thread::spawn(move || serve_once(&listener, "HTTP/1.1 404 Not Found", b""));

        assert_eq!(client.fetch(b"k", BOTH).await.unwrap(), None);
        let request = server.join().unwrap();
        assert!(contains(&request, b"x-keep: kept\r\n"));
        assert!(!contains(&request, b"custom-old"));
        assert!(contains(&request, b"x-auth: first\r\n"));
        assert!(contains(&request, b"x-auth: second\r\n"));
    }
}
