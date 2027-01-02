//! Client for version 2 of the remote cache protocol. Keys, values, and blobs
//! are opaque bytes; the caller decides what they contain.

pub mod auth;
#[cfg(test)]
mod test_server;

use std::{
    sync::Arc,
    time::{Duration, Instant},
};

use base64::{Engine as _, engine::general_purpose::URL_SAFE_NO_PAD};
use bytes::Bytes;
use reqwest::{
    Body, Response,
    header::{CONTENT_LENGTH, CONTENT_TYPE},
};
pub use reqwest::{
    Certificate, StatusCode,
    header::{HeaderMap, HeaderName, HeaderValue},
};
use serde::{Deserialize, Serialize};
use url::{ParseError, Url};
use vt_path::AbsolutePath;
use vt_str::Str;

use crate::auth::{Auth, AuthError, Operation};

/// Headers reserved for HTTP framing, routing, transport, or body encoding
/// that cannot be configured on a [`Client`].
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
];

/// States the protocol version of every request and response.
const PROTOCOL_HEADER: HeaderName = HeaderName::from_static("vp-remote-cache-protocol");
const PROTOCOL_VERSION: HeaderValue = HeaderValue::from_static("2");

/// States a store's key, as base64url without padding.
const KEY_HEADER: HeaderName = HeaderName::from_static("vp-remote-cache-key");

/// States the name of the blob of a store's entry.
const BLOB_HEADER: HeaderName = HeaderName::from_static("vp-remote-cache-blob");

/// Time allowed to establish a connection, including the TLS handshake.
const CONNECT_TIMEOUT: Duration = Duration::from_secs(10);

/// Time allowed for each read of a response. Until the response headers
/// arrive, it also bounds sending the request.
const READ_TIMEOUT: Duration = Duration::from_secs(60);

/// Time allowed until the response headers of a `POST /fetch` arrive, and for
/// each read of a response body that isn't a blob. A task waits for the fetch,
/// so a hung one should fail and retry sooner than after `READ_TIMEOUT`.
const IDLE_TIMEOUT: Duration = Duration::from_secs(10);

/// Total time allowed for a single `POST /fetch` request. Most responses take a
/// few KB, and one with 8 MiB of values, where the server stops adding keys,
/// still fits on a 4 Mbit/s connection.
const FETCH_TIMEOUT: Duration = Duration::from_secs(20);

/// The most bytes of a fetch response that are read. The server returns all the
/// entries of the first key that has any: at most 16, with values of up to
/// 4 MiB. The rest is for the keys and the encoding.
const MAX_FETCH_SIZE: usize = 68 * 1024 * 1024;

/// The most bytes that are read of other responses, except blobs. They are
/// empty or short messages.
const MAX_MESSAGE_SIZE: usize = 64 * 1024;

/// Idle timeout for pooled HTTP/1.1 keep-alive connections, kept below typical
/// NAT and edge proxy idle cutoffs to reduce stale-socket resets on reuse.
const POOL_IDLE_TIMEOUT: Duration = Duration::from_secs(30);

/// A failed remote cache operation. The messages name only the kind of
/// failure, so they are the same on every platform. The details, if any, are
/// in the source.
#[derive(Debug, thiserror::Error)]
pub enum Error {
    /// The endpoint isn't an HTTP or HTTPS URL that can have a path. The
    /// source is the parse error if it isn't a URL at all.
    #[error("invalid endpoint")]
    InvalidEndpoint(#[source] Option<ParseError>),
    /// A custom header is reserved for HTTP framing, routing, or transport.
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
    /// A response didn't arrive in time.
    #[error("network error")]
    Timeout,
    /// The server doesn't speak this version of the protocol, or isn't a
    /// remote cache at all: it responded with 400 or 404 without the header
    /// that every response of version 2 has. Other statuses don't say so,
    /// since a proxy in front of the server can send them itself.
    #[error("incompatible server: it must be upgraded to version 2 of the remote cache protocol")]
    IncompatibleServer,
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
    },
    /// The response body is larger than any the protocol allows.
    #[error("response is too large")]
    ResponseTooLarge,
    /// The body of a 200 fetch response isn't a list of results.
    #[error("malformed response")]
    MalformedResponse(#[source] ciborium::de::Error<std::io::Error>),
}

/// What a caller should do after a failed request.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RetryHint {
    /// The server couldn't be reached, didn't answer in time, or answered with
    /// an error that may pass (`408` and most `5xx`): retry the request.
    Retry,
    /// The server limits requests (`429`): don't send more for a while.
    Pause,
    /// A retry would fail the same way, and other requests may still succeed.
    /// The request failed locally, or the server refused it.
    GiveUp,
}

impl Error {
    /// What to do after this failure.
    #[must_use]
    pub const fn retry_hint(&self) -> RetryHint {
        match self {
            Self::Network(_) | Self::Timeout => RetryHint::Retry,
            Self::Status { status, .. } => match status.as_u16() {
                408 | 500 | 502..=504 | 506..=510 | 512..=599 => RetryHint::Retry,
                429 => RetryHint::Pause,
                _ => RetryHint::GiveUp,
            },
            Self::IncompatibleServer
            | Self::ResponseTooLarge
            | Self::MalformedResponse(_)
            | Self::InvalidEndpoint(_)
            | Self::InvalidHeader(_)
            | Self::InvalidHeaderValue(_)
            | Self::HttpClient(_)
            | Self::ReadBlob(_)
            | Self::Auth(_) => RetryHint::GiveUp,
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

/// The body of a fetch request.
#[derive(Serialize)]
struct FetchRequest<'a> {
    keys: Vec<&'a serde_bytes::Bytes>,
}

/// The body of a 200 fetch response.
#[derive(Deserialize)]
struct FetchResponse {
    results: Vec<KeyEntries>,
}

/// A fetched key and the entries stored under it.
#[derive(Debug, PartialEq, Eq, Deserialize)]
struct KeyEntries {
    #[serde(with = "serde_bytes")]
    key: Vec<u8>,
    /// The key's entries, newest first.
    entries: Vec<Entry>,
}

/// One of the entries stored under a key.
#[derive(Debug, PartialEq, Eq, Deserialize)]
pub struct Entry {
    /// The stored value.
    #[serde(with = "serde_bytes")]
    pub value: Vec<u8>,
    /// The name to download the entry's blob with, if it has one.
    pub blob: Option<Str>,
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
/// Each method sends a single HTTP/1.1 request and leaves retries, pauses, and
/// concurrency limits to the caller.
#[derive(Debug)]
pub struct Client {
    http: reqwest::Client,
    auth: Arc<dyn Auth>,
    /// Custom headers sent on every remote cache request, with every value
    /// marked sensitive. Kept off `http`'s `default_headers` so `auth` token
    /// requests (such as GitHub Actions OIDC) never send them.
    headers: HeaderMap,
    fetch_url: Url,
    store_url: Url,
    /// `{endpoint}/blob`, to which each upload and download appends a
    /// blob name.
    blob_url: Url,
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
        // store into a GET of a login page that responds with 200. Force
        // HTTP/1.1 connection pooling (even if another crate enables reqwest's
        // `http2` feature) so concurrent uploads and fetches get independent
        // sockets instead of sharing fate on one multiplexed H2 connection.
        // reqwest's default 15s TCP keep-alive stays enabled.
        let builder = reqwest::Client::builder()
            .http1_only()
            .connect_timeout(CONNECT_TIMEOUT)
            .read_timeout(READ_TIMEOUT)
            .pool_idle_timeout(POOL_IDLE_TIMEOUT)
            .redirect(reqwest::redirect::Policy::none())
            .tls_danger_accept_invalid_certs(tls.danger_accept_invalid_certs);
        let builder = match &tls.roots {
            TlsRoots::System { extra } => builder.tls_certs_merge(extra.iter().cloned()),
            TlsRoots::Only(roots) => builder.tls_certs_only(roots.iter().cloned()),
        };
        // reqwest picks native-tls whenever another crate in the build enables
        // it, so name the backend this crate configures.
        #[cfg(windows)]
        let builder = builder.tls_backend_native();
        #[cfg(not(windows))]
        let builder = builder.tls_backend_rustls();
        let http = builder.build().map_err(Error::HttpClient)?;
        Ok(Self { http, auth, headers: sanitized_headers, fetch_url, store_url, blob_url })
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
        headers.insert(PROTOCOL_HEADER, PROTOCOL_VERSION);
        Ok(headers)
    }

    fn blob_url(&self, name: &str) -> Result<Url, Error> {
        let mut url = self.blob_url.clone();
        url.path_segments_mut().map_err(|()| Error::InvalidEndpoint(None))?.push(name);
        Ok(url)
    }

    /// Fetch the entries stored under each of `keys`, the ones wanted most
    /// first, with one `POST {endpoint}/fetch`. Returns the entries of the first
    /// key, newest first, then those of the next one, and so on. The server may
    /// leave out the entries of later keys to keep its answer small.
    ///
    /// # Errors
    ///
    /// Returns an error if the credentials can't be obtained, the request
    /// fails, the server responds with a status other than 200 or 404, or the
    /// body of a 200 response isn't a list of results.
    #[tracing::instrument(level = "debug", skip_all)]
    pub async fn fetch(&self, keys: &[impl AsRef<[u8]> + Sync]) -> Result<Vec<Entry>, Error> {
        let start = Instant::now();
        let headers = self.request_headers(Operation::Fetch).await?;
        let body = encode_fetch_request(keys);
        let request = self
            .http
            .post(self.fetch_url.clone())
            .headers(headers)
            .header(CONTENT_TYPE, "application/cbor")
            .body(body);
        let results = tokio::time::timeout(FETCH_TIMEOUT, send_fetch(request, start))
            .await
            .map_err(|_| Error::Timeout)??;
        Ok(in_order_of(keys, results))
    }

    /// Start downloading the blob `name` with `GET {endpoint}/blob/{name}`. Its
    /// chunks are read from the returned [`Download`] as they arrive.
    ///
    /// # Errors
    ///
    /// Returns an error if the credentials can't be obtained, the request
    /// fails, or the server responds with a status other than 200.
    #[tracing::instrument(level = "debug", skip_all)]
    pub async fn download(&self, name: &str) -> Result<Download, Error> {
        let start = Instant::now();
        let url = self.blob_url(name)?;
        let headers = self.request_headers(Operation::Download).await?;
        let response = self.http.get(url).headers(headers).send().await.map_err(network_error)?;
        log_response(&response, start);
        Ok(Download { response: check_status(response).await? })
    }

    /// Upload the file at `path` as the blob `name` with
    /// `PUT {endpoint}/blob/{name}`. No download finds the blob until a
    /// [`Self::store`] names it.
    ///
    /// # Errors
    ///
    /// Returns an error if the credentials can't be obtained, the file can't
    /// be opened, the request fails, or the server responds with a status
    /// other than 200.
    #[tracing::instrument(level = "debug", skip_all)]
    pub async fn upload(&self, name: &str, path: &AbsolutePath) -> Result<(), Error> {
        let start = Instant::now();
        let url = self.blob_url(name)?;
        let mut headers = self.request_headers(Operation::Upload).await?;
        let file = tokio::fs::File::open(path).await.map_err(Error::ReadBlob)?;
        let length = file.metadata().await.map_err(Error::ReadBlob)?.len();
        // A body streamed from a file has no known length, and the server
        // refuses a write that doesn't state one.
        headers.insert(CONTENT_LENGTH, length.into());
        tracing::debug!(bytes = length, "sending a remote cache blob");
        self.write(self.http.put(url).headers(headers).body(Body::from(file)), start).await
    }

    /// Store an entry with `value` under `key` with `POST {endpoint}/store`.
    /// If `blob` names the entry's blob, it must be uploaded first with
    /// [`Self::upload`]; the server responds with 404 if it doesn't have it.
    ///
    /// # Errors
    ///
    /// Returns an error if the credentials can't be obtained, the request
    /// fails, or the server responds with a status other than 200.
    ///
    /// # Panics
    ///
    /// Panics if `blob` has characters that a header can't carry. No server
    /// accepts such a name.
    #[tracing::instrument(level = "debug", skip_all)]
    pub async fn store(&self, key: &[u8], value: &[u8], blob: Option<&str>) -> Result<(), Error> {
        let start = Instant::now();
        let mut headers = self.request_headers(Operation::Store).await?;
        let key = URL_SAFE_NO_PAD.encode(key);
        headers.insert(KEY_HEADER, key.try_into().expect("base64url is a valid header value"));
        if let Some(blob) = blob {
            headers
                .insert(BLOB_HEADER, blob.try_into().expect("a blob name is a valid header value"));
        }
        tracing::debug!(value_bytes = value.len(), blob, "sending a remote cache store");
        let request = self.http.post(self.store_url.clone()).headers(headers).body(value.to_vec());
        self.write(request, start).await
    }

    /// Send an upload or a store.
    async fn write(&self, request: reqwest::RequestBuilder, start: Instant) -> Result<(), Error> {
        let response = request
            .header(CONTENT_TYPE, "application/octet-stream")
            .send()
            .await
            .map_err(network_error)?;
        log_response(&response, start);
        // The response says nothing more. Read the body anyway, so the
        // connection can be reused.
        read_body(check_status(response).await?, MAX_MESSAGE_SIZE).await?;
        Ok(())
    }
}

/// Send a fetch and read its response.
async fn send_fetch(
    request: reqwest::RequestBuilder,
    start: Instant,
) -> Result<Vec<KeyEntries>, Error> {
    let response = tokio::time::timeout(IDLE_TIMEOUT, request.send())
        .await
        .map_err(|_| Error::Timeout)?
        .map_err(network_error)?;
    log_response(&response, start);
    if response.status() == StatusCode::NOT_FOUND && speaks_protocol(&response) {
        // None of the keys has an entry. Read the body so the connection
        // can be reused. It doesn't matter if that fails, because the
        // status alone is the answer.
        let _ = read_body(response, MAX_MESSAGE_SIZE).await;
        return Ok(Vec::new());
    }
    let body = read_body(check_status(response).await?, MAX_FETCH_SIZE).await?;
    tracing::debug!(
        bytes = body.len(),
        elapsed = ?start.elapsed(),
        "remote cache fetch received"
    );
    decode_fetch_response(&body)
}

/// Read the body of `response`, which isn't a blob, unless it's larger than
/// `max_size`.
async fn read_body(mut response: Response, max_size: usize) -> Result<Vec<u8>, Error> {
    let mut body = Vec::new();
    while let Some(chunk) = tokio::time::timeout(IDLE_TIMEOUT, response.chunk())
        .await
        .map_err(|_| Error::Timeout)?
        .map_err(network_error)?
    {
        if body.len() + chunk.len() > max_size {
            return Err(Error::ResponseTooLarge);
        }
        body.extend_from_slice(&chunk);
    }
    Ok(body)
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

/// Whether `response` comes from a server that speaks version 2 of the protocol
/// or a later one, which states its version on every response.
fn speaks_protocol(response: &Response) -> bool {
    response.headers().contains_key(PROTOCOL_HEADER)
}

/// Only HTTP 200 counts as success. For other statuses, the error includes the
/// message in the response body.
async fn check_status(response: Response) -> Result<Response, Error> {
    let status = response.status();
    if status == StatusCode::OK {
        return Ok(response);
    }
    if matches!(status, StatusCode::BAD_REQUEST | StatusCode::NOT_FOUND)
        && !speaks_protocol(&response)
    {
        return Err(Error::IncompatibleServer);
    }
    let message = read_body(response, MAX_MESSAGE_SIZE).await.ok().and_then(|body| {
        let text = std::str::from_utf8(&body).ok()?.trim();
        (!text.is_empty()).then(|| ServerMessage(Str::from(text)))
    });
    Err(Error::Status { status, message })
}

fn network_error(err: reqwest::Error) -> Error {
    Error::Network(err.without_url())
}

fn encode_fetch_request(keys: &[impl AsRef<[u8]>]) -> Vec<u8> {
    let request = FetchRequest { keys: keys.iter().map(|key| key.as_ref().into()).collect() };
    let mut bytes = Vec::new();
    ciborium::into_writer(&request, &mut bytes)
        .expect("encoding byte strings into a Vec can't fail");
    bytes
}

fn decode_fetch_response(body: &[u8]) -> Result<Vec<KeyEntries>, Error> {
    let response: FetchResponse = ciborium::from_reader(body).map_err(Error::MalformedResponse)?;
    Ok(response.results)
}

/// The entries in `results` in the order of `keys`. They are matched by key,
/// since a key without entries has no result.
fn in_order_of(keys: &[impl AsRef<[u8]>], mut results: Vec<KeyEntries>) -> Vec<Entry> {
    keys.iter()
        .filter_map(|key| {
            let index = results.iter().position(|result| result.key == key.as_ref())?;
            Some(results.swap_remove(index).entries)
        })
        .flatten()
        .collect()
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

#[cfg(test)]
mod tests {
    use std::{
        io::{Read as _, Write as _},
        net::TcpListener,
    };

    use reqwest::header::{HeaderName, HeaderValue};
    use vt_path::AbsolutePathBuf;

    use super::*;
    use crate::{
        auth::{Anonymous, AuthHeaders},
        test_server::{
            TestCa, contains, no_request_waiting, serve_once, serve_raw_once, serve_tls_once,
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

    #[test]
    fn fetch_request_is_a_cbor_map_of_keys() {
        let expected = [b"\xa1\x64keys\x82".as_slice(), b"\x41k", b"\x42\x00\xff"].concat();
        assert_eq!(encode_fetch_request(&[b"k".as_slice(), &[0x00, 0xff]]), expected);
    }

    fn cbor_map(fields: Vec<(&str, ciborium::Value)>) -> ciborium::Value {
        ciborium::Value::Map(fields.into_iter().map(|(name, value)| (name.into(), value)).collect())
    }

    fn cbor_bytes(bytes: &[u8]) -> ciborium::Value {
        ciborium::Value::Bytes(bytes.to_vec())
    }

    fn encode_cbor(value: &ciborium::Value) -> Vec<u8> {
        let mut bytes = Vec::new();
        ciborium::into_writer(value, &mut bytes).unwrap();
        bytes
    }

    /// A 200 response body with `results`.
    fn fetch_response(results: Vec<ciborium::Value>) -> Vec<u8> {
        encode_cbor(&cbor_map(vec![("results", ciborium::Value::Array(results))]))
    }

    #[test]
    fn decodes_fetch_responses_in_order_and_skips_unknown_fields() {
        let body = encode_cbor(&cbor_map(vec![
            ("later", cbor_map(vec![("nested", 1.into())])),
            (
                "results",
                ciborium::Value::Array(vec![
                    cbor_map(vec![
                        ("key", cbor_bytes(b"z")),
                        (
                            "entries",
                            ciborium::Value::Array(vec![
                                cbor_map(vec![
                                    ("value", cbor_bytes(b"\x00newest")),
                                    ("later", true.into()),
                                    ("blob", "sha256-2".into()),
                                ]),
                                cbor_map(vec![
                                    ("blob", ciborium::Value::Null),
                                    ("value", cbor_bytes(b"older")),
                                ]),
                            ]),
                        ),
                        ("later", "field".into()),
                    ]),
                    cbor_map(vec![
                        ("key", cbor_bytes(b"\xff")),
                        ("entries", ciborium::Value::Array(vec![])),
                    ]),
                ]),
            ),
        ]));
        assert_eq!(
            decode_fetch_response(&body).unwrap(),
            [
                KeyEntries {
                    key: b"z".to_vec(),
                    entries: vec![
                        Entry { value: b"\x00newest".to_vec(), blob: Some(Str::from("sha256-2")) },
                        Entry { value: b"older".to_vec(), blob: None },
                    ],
                },
                KeyEntries { key: b"\xff".to_vec(), entries: vec![] },
            ]
        );
    }

    #[test]
    fn entries_are_in_the_order_of_the_keys() {
        let result = |key: &str, values: &[&str]| KeyEntries {
            key: key.into(),
            entries: values
                .iter()
                .map(|value| Entry { value: (*value).into(), blob: None })
                .collect(),
        };
        let keys = ["first", "second", "third"];
        for (results, expected) in [
            (
                vec![
                    result("third", &["4"]),
                    result("second", &["3", "2"]),
                    result("first", &["1"]),
                ],
                ["1", "3", "2", "4"].as_slice(),
            ),
            // `first` and `second` have no entries, and nobody asked for `other`.
            (vec![result("other", &["5"]), result("third", &["4"])], &["4"]),
            (vec![], &[]),
        ] {
            let entries = in_order_of(&keys, results);
            let values: Vec<_> =
                entries.iter().map(|entry| std::str::from_utf8(&entry.value).unwrap()).collect();
            assert_eq!(values, expected);
        }
    }

    #[test]
    fn rejects_malformed_fetch_responses() {
        let with_entry = |entry| {
            fetch_response(vec![cbor_map(vec![
                ("key", cbor_bytes(b"k")),
                ("entries", ciborium::Value::Array(vec![entry])),
            ])])
        };
        for body in [
            b"\xffnot cbor".to_vec(),
            // An answer in protocol version 1.
            encode_cbor(&cbor_map(vec![
                ("kind", "exact".into()),
                ("entries", ciborium::Value::Array(vec![])),
            ])),
            // The value must be a byte string.
            with_entry(cbor_map(vec![("value", 1.into()), ("blob", ciborium::Value::Null)])),
            with_entry(cbor_map(vec![("blob", ciborium::Value::Null)])),
        ] {
            let error = decode_fetch_response(&body).unwrap_err();
            assert!(matches!(error, Error::MalformedResponse(_)), "{error:?}");
            assert_eq!(error.to_string(), "malformed response");
        }
    }

    #[test]
    fn retry_hint_of_each_status() {
        for (codes, hint) in [
            ([408, 500, 502, 503, 504, 520, 524].as_slice(), RetryHint::Retry),
            (&[429], RetryHint::Pause),
            (&[400, 401, 403, 404, 413, 501, 505, 511], RetryHint::GiveUp),
        ] {
            for code in codes {
                let status = StatusCode::from_u16(*code).unwrap();
                assert_eq!(Error::Status { status, message: None }.retry_hint(), hint, "{code}");
            }
        }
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

    #[tokio::test]
    async fn fetch_posts_the_keys_as_cbor() {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let client = client_for(&listener);
        let body = fetch_response(vec![cbor_map(vec![
            ("key", cbor_bytes(b"k2")),
            (
                "entries",
                ciborium::Value::Array(vec![cbor_map(vec![
                    ("value", cbor_bytes(b"v")),
                    ("blob", ciborium::Value::Null),
                ])]),
            ),
        ])]);
        let server = std::thread::spawn(move || serve_once(&listener, "HTTP/1.1 200 OK", &body));

        assert_eq!(
            client.fetch(&[b"k1", b"k2"]).await.unwrap(),
            [Entry { value: b"v".to_vec(), blob: None }]
        );

        let request = server.join().unwrap();
        assert!(request.starts_with(b"POST /projects/test/fetch HTTP/1.1\r\n"));
        assert!(contains(&request, b"content-type: application/cbor\r\n"));
        let keys = encode_fetch_request(&[b"k1", b"k2"]);
        assert!(request.ends_with(&[b"\r\n\r\n".as_slice(), &keys].concat()));
    }

    #[tokio::test]
    async fn fetch_of_missing_entries_is_empty() {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let client = client_for(&listener);
        let server = std::thread::spawn(move || {
            serve_once(&listener, "HTTP/1.1 404 Not Found", b"Not found")
        });

        assert_eq!(client.fetch(&[b"k"]).await.unwrap(), []);
        server.join().unwrap();
    }

    #[tokio::test]
    async fn fetch_ignores_an_incomplete_404_body() {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let client = client_for(&listener);
        // The connection closes before the announced length arrives.
        let server = std::thread::spawn(move || {
            serve_raw_once(&listener, b"HTTP/1.1 404 Not Found\r\nvp-remote-cache-protocol: 2\r\ncontent-length: 100\r\n\r\nNot")
        });

        assert_eq!(client.fetch(&[b"k"]).await.unwrap(), []);
        server.join().unwrap();
    }

    #[tokio::test]
    async fn fetch_fails_on_an_error_status() {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let client = client_for(&listener);
        let server = std::thread::spawn(move || {
            serve_raw_once(
                &listener,
                b"HTTP/1.1 503 Service Unavailable\r\nconnection: close\r\ncontent-length: 9\r\n\r\ntry later",
            )
        });

        let error = client.fetch(&[b"k"]).await.unwrap_err();
        assert!(
            matches!(error, Error::Status { status: StatusCode::SERVICE_UNAVAILABLE, .. }),
            "{error:?}"
        );
        assert_eq!(error.to_string(), "HTTP status 503");
        assert_eq!(std::error::Error::source(&error).unwrap().to_string(), "try later");
        server.join().unwrap();
    }

    /// A server that sends nothing, and one that sends only part of the body.
    #[tokio::test]
    async fn fetch_that_stalls_times_out() {
        for sent in ["", "HTTP/1.1 200 OK\r\ncontent-length: 100\r\n\r\npart"] {
            let listener = TcpListener::bind("127.0.0.1:0").unwrap();
            let client = client_for(&listener);
            let (stalled_sender, stalled) = tokio::sync::oneshot::channel();
            let (stop_sender, stop) = std::sync::mpsc::channel::<()>();
            let server = std::thread::spawn(move || {
                let (mut stream, _) = listener.accept().unwrap();
                assert_ne!(stream.read(&mut [0; 1024]).unwrap(), 0);
                stream.write_all(sent.as_bytes()).unwrap();
                stalled_sender.send(()).unwrap();
                // Keep the connection open until the client has given up.
                let _ = stop.recv();
            });

            let (fetched, ()) = tokio::join!(client.fetch(&[b"k"]), async {
                stalled.await.unwrap();
                // With the clock paused, the timeout passes as soon as nothing
                // else is left to do.
                tokio::time::pause();
            });
            tokio::time::resume();
            let error = fetched.unwrap_err();
            assert!(matches!(error, Error::Timeout), "{sent:?}: {error:?}");
            assert_eq!(error.retry_hint(), RetryHint::Retry);
            drop(stop_sender);
            server.join().unwrap();
        }
    }

    #[tokio::test]
    async fn endless_fetch_response_is_not_read_to_the_end() {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let client = client_for(&listener);
        let server = std::thread::spawn(move || {
            let (mut stream, _) = listener.accept().unwrap();
            assert_ne!(stream.read(&mut [0; 1024]).unwrap(), 0);
            stream.write_all(b"HTTP/1.1 200 OK\r\nconnection: close\r\n\r\n").unwrap();
            while stream.write_all(&[0; 16 * 1024]).is_ok() {}
        });

        let error = client.fetch(&[b"k"]).await.unwrap_err();
        assert!(matches!(error, Error::ResponseTooLarge), "{error:?}");
        assert_eq!(error.retry_hint(), RetryHint::GiveUp);
        // Let the client close the connection, which ends the server.
        while !server.is_finished() {
            tokio::task::yield_now().await;
        }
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
    async fn upload_puts_the_file_with_its_length() {
        let dir = tempfile::tempdir().unwrap();
        let path = AbsolutePathBuf::new(dir.path().join("archive.tar.zst")).unwrap();
        std::fs::write(path.as_path(), b"archive bytes").unwrap();
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let client = client_for(&listener);
        let server = std::thread::spawn(move || {
            [
                serve_once(&listener, "HTTP/1.1 200 OK", b"\xa0"),
                serve_once(&listener, "HTTP/1.1 500 Internal Server Error", b"storage failed\n"),
            ]
        });

        client.upload("sha256-7", &path).await.unwrap();
        let error = client.upload("sha256-7", &path).await.unwrap_err();
        assert_eq!(error.to_string(), "HTTP status 500");
        assert_eq!(std::error::Error::source(&error).unwrap().to_string(), "storage failed");

        for request in server.join().unwrap() {
            assert!(request.starts_with(b"PUT /projects/test/blob/sha256-7 HTTP/1.1\r\n"));
            assert!(contains(&request, b"content-type: application/octet-stream\r\n"));
            assert!(contains(&request, b"content-length: 13\r\n"));
            assert!(!contains(&request, b"transfer-encoding"));
            assert!(request.ends_with(b"\r\n\r\narchive bytes"));
        }
    }

    #[tokio::test]
    async fn upload_of_a_missing_file_is_not_sent() {
        let dir = tempfile::tempdir().unwrap();
        let path = AbsolutePathBuf::new(dir.path().join("missing")).unwrap();
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();

        let error = client_for(&listener).upload("sha256-7", &path).await.unwrap_err();
        assert!(matches!(error, Error::ReadBlob(_)), "{error:?}");
        assert!(no_request_waiting(&listener));
    }

    #[tokio::test]
    async fn store_posts_the_value_and_names_the_key_and_blob_in_headers() {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let client = client_for(&listener);
        // `0xff` can't start a CBOR item, so the second body doesn't decode.
        let server = std::thread::spawn(move || {
            [
                serve_once(&listener, "HTTP/1.1 200 OK", b"\xa0"),
                serve_once(&listener, "HTTP/1.1 200 OK", b"\xffnot cbor"),
            ]
        });

        // In base64url, this key has `-` and `_`, and would have padding.
        client.store(&[0xfb, 0xff, 0xfe, 0x00], b"value", Some("sha256-7")).await.unwrap();
        client.store(b"k", b"value", None).await.unwrap();

        let [with_blob, without_blob] = server.join().unwrap();
        for request in [&with_blob, &without_blob] {
            assert!(request.starts_with(b"POST /projects/test/store HTTP/1.1\r\n"));
            assert!(contains(request, b"content-type: application/octet-stream\r\n"));
            assert!(contains(request, b"content-length: 5\r\n"));
            assert!(request.ends_with(b"\r\n\r\nvalue"));
        }
        assert!(contains(&with_blob, b"vp-remote-cache-key: -__-AA\r\n"));
        assert!(contains(&with_blob, b"vp-remote-cache-blob: sha256-7\r\n"));
        assert!(contains(&without_blob, b"vp-remote-cache-key: aw\r\n"));
        assert!(!contains(&without_blob, b"vp-remote-cache-blob"));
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

        let error = client.store(b"k", b"v", None).await.unwrap_err();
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
                Operation::Upload => "upload",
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
            assert_eq!(client.fetch(&[b"k"]).await.unwrap(), []);
        })
        .await;
        assert!(contains(&fetch, b"x-operation: fetch\r\n"));

        let download = request_with_auth(Arc::clone(&auth), |client| async move {
            client.download("7").await.unwrap_err();
        })
        .await;
        assert!(contains(&download, b"x-operation: download\r\n"));

        let dir = tempfile::tempdir().unwrap();
        let path = AbsolutePathBuf::new(dir.path().join("archive")).unwrap();
        std::fs::write(path.as_path(), b"blob").unwrap();
        let upload = request_with_auth(Arc::clone(&auth), |client| async move {
            client.upload("7", &path).await.unwrap_err();
        })
        .await;
        assert!(contains(&upload, b"x-operation: upload\r\n"));

        let store = request_with_auth(auth, |client| async move {
            client.store(b"k", b"v", None).await.unwrap_err();
        })
        .await;
        assert!(contains(&store, b"x-operation: store\r\n"));

        for request in [fetch, download, upload, store] {
            assert!(contains(&request, b"vp-remote-cache-protocol: 2\r\n"));
        }
    }

    /// Servers of version 1 answer a fetch or a store with 400, and an upload
    /// with 404. A 401 can come from a proxy, so it doesn't say anything about
    /// the server.
    #[tokio::test]
    async fn refusal_without_a_protocol_version_is_an_incompatible_server() {
        let dir = tempfile::tempdir().unwrap();
        let path = AbsolutePathBuf::new(dir.path().join("archive")).unwrap();
        std::fs::write(path.as_path(), b"blob").unwrap();
        for (status, incompatible) in
            [("400 Bad Request", true), ("404 Not Found", true), ("401 Unauthorized", false)]
        {
            let listener = TcpListener::bind("127.0.0.1:0").unwrap();
            let client = client_for(&listener);
            let server = std::thread::spawn(move || {
                let response = vt_str::format!(
                    "HTTP/1.1 {status}\r\nconnection: close\r\ncontent-length: 0\r\n\r\n"
                );
                for _ in 0..4 {
                    serve_raw_once(&listener, response.as_bytes());
                }
            });
            for error in [
                client.fetch(&[b"k"]).await.unwrap_err(),
                client.download("7").await.unwrap_err(),
                client.upload("7", &path).await.unwrap_err(),
                client.store(b"k", b"v", None).await.unwrap_err(),
            ] {
                assert_eq!(
                    matches!(error, Error::IncompatibleServer),
                    incompatible,
                    "{status}: {error:?}"
                );
                assert_eq!(error.retry_hint(), RetryHint::GiveUp);
            }
            server.join().unwrap();
        }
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
            client.fetch(&[b"k"]).await.unwrap_err(),
            client.download("7").await.unwrap_err(),
            client.store(b"k", b"v", None).await.unwrap_err(),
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

    /// The `ClientHello` record that a fetch from an HTTPS endpoint starts
    /// its connection with.
    async fn client_hello_of_a_fetch() -> Vec<u8> {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        let client = Client::new(
            &vt_str::format!("https://127.0.0.1:{port}/projects/test"),
            Arc::new(Anonymous),
            HeaderMap::new(),
            &TlsConfig::default(),
        )
        .unwrap();
        let server = std::thread::spawn(move || read_client_hello(&listener));

        let error = client.fetch(&[b"k"]).await.unwrap_err();
        assert!(matches!(error, Error::Network(_)), "{error:?}");
        server.join().unwrap()
    }

    #[tokio::test]
    async fn uses_http1_only_over_tls() {
        // HTTP/1.1 only: the ALPN extension lists http/1.1 and must not offer h2.
        let client_hello = client_hello_of_a_fetch().await;
        assert!(contains(&client_hello, b"\x08http/1.1"));
        assert!(!contains(&client_hello, b"\x02h2"));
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
    async fn fetch_over_tls(ca: &TestCa, tls: &TlsConfig) -> (Result<Vec<Entry>, Error>, bool) {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        let client = Client::new(
            &vt_str::format!("https://127.0.0.1:{port}/projects/test"),
            Arc::new(Anonymous),
            HeaderMap::new(),
            tls,
        )
        .unwrap();
        let config = ca.server_config();
        let server = std::thread::spawn(move || {
            serve_tls_once(&listener, config, "HTTP/1.1 404 Not Found").is_some()
        });

        let fetched = client.fetch(&[b"k"]).await;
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
            assert_eq!(fetched.unwrap(), [], "{tls:?}");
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
        let mut command = fspy_subprocess_test::command_for_fn!((), |()| {
            let system = TestCa::new("vp test system root");
            let other = TestCa::new("vp test other root");
            std::fs::write(std::env::var_os("SSL_CERT_FILE").unwrap(), system.pem()).unwrap();

            let runtime =
                tokio::runtime::Builder::new_current_thread().enable_all().build().unwrap();
            runtime.block_on(async {
                for roots in [TlsRoots::default(), TlsRoots::Only(vec![system.certificate()])] {
                    let tls = TlsConfig { roots, ..TlsConfig::default() };
                    let (fetched, served) = fetch_over_tls(&system, &tls).await;
                    assert_eq!(fetched.unwrap(), [], "{tls:?}");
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
            assert_eq!(fetched.unwrap(), [], "{tls:?}");
            assert!(served);
        }
    }

    #[tokio::test]
    async fn network_errors_leave_out_the_url() {
        let endpoint = "http://user:password@127.0.0.1:0/projects/test?token=secret";
        let client =
            Client::new(endpoint, Arc::new(Anonymous), HeaderMap::new(), &TlsConfig::default())
                .unwrap();

        let error = client.fetch(&[b"k"]).await.unwrap_err();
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
            assert_eq!(error.retry_hint(), RetryHint::GiveUp);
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

        assert_eq!(client.fetch(&[b"k"]).await.unwrap(), []);
        client.download("7").await.unwrap_err();
        client.store(b"k", b"v", None).await.unwrap();

        for request in server.join().unwrap() {
            assert!(contains(&request, b"cf-access-client-id: client-id-value\r\n"));
            assert!(contains(&request, b"cf-access-client-secret: super-secret-value\r\n"));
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

        client.store(b"k", b"v", None).await.unwrap();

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

        assert_eq!(client.fetch(&[b"k"]).await.unwrap(), []);
        let request = server.join().unwrap();
        assert!(contains(&request, b"x-keep: kept\r\n"));
        assert!(!contains(&request, b"custom-old"));
        assert!(contains(&request, b"x-auth: first\r\n"));
        assert!(contains(&request, b"x-auth: second\r\n"));
    }
}
