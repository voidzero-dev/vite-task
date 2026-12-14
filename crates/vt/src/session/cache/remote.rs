//! The remote cache tier. After a local miss, a run looks its task up in the
//! remote cache, and a run that writes to it uploads what it recorded
//! locally. The remote cache holds four kinds of record, each under a
//! 256-bit key (see [`super::model`]). Keys, values and blobs are opaque bytes
//! to the server:
//!
//! | Record      | Value                                   | Blob               |
//! | ----------- | --------------------------------------- | ------------------ |
//! | Index entry | wincode([`IndexEntry`])                 |                    |
//! | Selector    | zstd(wincode(`Selector`))               |                    |
//! | Result      | zstd(wincode([`RemoteValue`]))          | The output archive |
//! | Manifest    | zstd(wincode([`Manifest`]))             |                    |
//!
//! An index entry carries a selector of at most [`INLINE_SELECTOR_MAX`]
//! bytes, in the form its own record would hold, and such a selector has no
//! record of its own.
//!
//! A key keeps its newest entries. Under a result's key those are the states
//! of the envs the task's tools asked for, which no key covers: a lookup
//! takes the first entry whose envs match the current ones. Requests still carry an empty
//! `secondary_key`, which servers that predate these records require, and a
//! `fallback` response is a miss.

mod retry;

use std::{
    collections::BTreeMap,
    fs::File,
    io::{self, Read as _, Write as _},
    sync::{Arc, LazyLock, Mutex, OnceLock, PoisonError},
    time::{Duration, Instant},
};

use bytes::Bytes;
use rustc_hash::FxHashMap;
use serde::Serialize;
use tokio::sync::{Semaphore, mpsc};
use tokio_util::{sync::CancellationToken, task::TaskTracker};
use tracing::Instrument as _;
use vt_path::{AbsolutePath, AbsolutePathBuf, RelativePathBuf};
use vt_plan::remote_cache::{
    HeaderName, RemoteCacheAuth, RemoteCacheHeaders, ResolvedRemoteCacheConfig,
};
pub(super) use vt_remote_cache::StoreBlob;
use vt_remote_cache::{
    Client, Download, Entry, Fetched, HeaderMap, HeaderName as HttpHeaderName, HeaderValue,
    PROTOCOL_VERSION, Partition, RetryHint, TlsConfig,
    auth::{Anonymous, Auth, GithubOidc},
};
use vt_str::Str;
use wincode::{SchemaRead, SchemaReadOwned, SchemaWrite, error::WriteError};

use self::retry::{OutageBreaker, RateLimit, RetryAction, RetryConfig, RetryableError};
use super::{
    CacheEntryValue, CacheMiss, TaskCacheConfig, archive, deserialize_cache,
    model::{Digest, Origin},
    owned::Told,
    serialize_cache,
    state::StateFile,
};
use crate::session::execute::{fingerprint::PostRunFingerprint, pipe::StdOutput};

/// If set, remote cache retries use zero backoff delay while keeping
/// production attempt counts and circuit-breaker thresholds. Internal: tests
/// set this so retry and circuit-breaker scenarios run deterministically
/// without sleeping.
pub const NO_BACKOFF_ENV: &str = "VP_RUN_INTERNAL_REMOTE_CACHE_NO_BACKOFF";

/// Maximum number of fetches in flight per endpoint. A lookup sends its index,
/// selector and result fetches in parallel, and so do the other tasks that
/// start with it. The reference server admits 32 reads per isolate and holds
/// the rest for up to 10 seconds, which is also the fetch timeout.
const MAX_CONCURRENT_FETCHES: usize = 16;

/// Maximum number of concurrent remote cache uploads in flight per endpoint.
///
/// Bounding uploads per endpoint shapes bursts against backends with
/// per-isolate admission limits, prevents uplink thrashing, and caps open
/// archive file handles.
const MAX_CONCURRENT_STORES: usize = 4;

/// Why an entry wasn't uploaded.
#[derive(Debug, thiserror::Error)]
pub enum UploadError {
    #[error(transparent)]
    Remote(#[from] vt_remote_cache::Error),
    #[error("failed to encode the cache entry")]
    Encode(#[from] WriteError),
    #[error("failed to compress the cache entry")]
    Compress(#[source] io::Error),
    /// The entry's value is larger than any client reads back.
    #[error("cache entry is larger than {} MiB", MAX_VALUE_SIZE >> 20)]
    TooLarge,
    /// Ctrl-C cancelled the upload before it finished.
    #[error("interrupted")]
    Interrupted,
    /// The remote cache endpoint recently failed repeatedly, so this upload
    /// was skipped during the outage cooldown window.
    #[error("remote cache temporarily unavailable")]
    Unavailable,
}

impl RetryableError for UploadError {
    fn retry_action(&self) -> RetryAction {
        match self {
            Self::Remote(err) => RetryAction::Failed(err.retry_hint()),
            Self::Interrupted => RetryAction::Cancelled,
            Self::Encode(_) | Self::Compress(_) | Self::TooLarge | Self::Unavailable => {
                RetryAction::Failed(RetryHint::Local)
            }
        }
    }

    fn unavailable() -> Self {
        Self::Unavailable
    }

    fn cancelled() -> Self {
        Self::Interrupted
    }
}

/// Why no entry could be read from the remote cache. It's a cache miss, and
/// the message is its reason. The message names only the kind of failure, so
/// it's the same on every platform.
#[derive(Debug, thiserror::Error)]
pub enum ReadError {
    #[error("remote cache fetch failed")]
    Fetch(#[source] vt_remote_cache::Error),
    #[error("remote cache download failed")]
    Download(#[source] vt_remote_cache::Error),
    #[error("remote cache value is corrupt")]
    CorruptValue(#[source] DecodeValueError),
    /// The value isn't the one its key names: a selector with another
    /// digest, or a result whose recorded inputs give another fingerprint.
    #[error("remote cache entry doesn't match its key")]
    MismatchedKey,
    /// The value has an output archive but the entry has no blob, or the
    /// other way around, or the value names output files without an archive.
    #[error("remote cache entry's blob doesn't match its value")]
    MismatchedBlob,
    #[error("downloaded archive is corrupt")]
    CorruptArchive(#[source] io::Error),
    #[error("failed to write the downloaded archive")]
    WriteArchive(#[source] io::Error),
    #[error("remote cache entry couldn't be validated")]
    Validate(#[source] anyhow::Error),
    #[error("failed to encode the cache key")]
    Encode(#[from] WriteError),
    /// The run was cancelled, by Ctrl-C or fast-fail, before the read
    /// finished. The task doesn't start then, so this miss isn't reported.
    #[error("cancelled")]
    Cancelled,
    /// The remote cache endpoint recently failed repeatedly, so this read was
    /// skipped during the outage cooldown window.
    #[error("remote cache temporarily unavailable")]
    Unavailable,
}

impl RetryableError for ReadError {
    fn retry_action(&self) -> RetryAction {
        match self {
            Self::Fetch(err) | Self::Download(err) => RetryAction::Failed(err.retry_hint()),
            Self::Cancelled => RetryAction::Cancelled,
            Self::Encode(_) | Self::Unavailable => RetryAction::Failed(RetryHint::Local),
            // `WriteArchive` happens only after `GET /blob` returned `200 OK`,
            // so the endpoint is healthy and should close a half-open probe.
            Self::WriteArchive(_)
            | Self::CorruptValue(_)
            | Self::MismatchedKey
            | Self::MismatchedBlob
            | Self::CorruptArchive(_)
            | Self::Validate(_) => RetryAction::Failed(RetryHint::Permanent),
        }
    }

    fn unavailable() -> Self {
        Self::Unavailable
    }

    fn cancelled() -> Self {
        Self::Cancelled
    }
}

impl ReadError {
    pub(super) fn into_miss(self) -> CacheMiss {
        CacheMiss::RemoteReadFailed(Arc::new(self))
    }
}

/// Why a fetched value is corrupt.
#[derive(Debug, thiserror::Error)]
pub enum DecodeValueError {
    #[error(transparent)]
    Decompress(io::Error),
    #[error("value decompresses to more than {} MiB", MAX_VALUE_SIZE >> 20)]
    TooLarge,
    #[error(transparent)]
    Decode(wincode::error::ReadError),
}

/// An endpoint, its auth, and its custom headers. Each has its own client.
#[derive(Debug, PartialEq, Eq, Hash)]
struct ClientKey {
    url: Arc<str>,
    auth: RemoteCacheAuth,
    headers: Arc<[(HeaderName, vt_plan::remote_cache::Secret)]>,
}

/// Per-endpoint client and session resilience state (upload concurrency cap,
/// `429` cooldown gates, and read/store outage circuit breakers).
#[derive(Debug)]
pub(super) struct RemoteEndpoint {
    client: Client,
    /// Bounds the fetches in flight for this endpoint.
    fetch_permits: Semaphore,
    /// Bounds concurrent uploads in flight for this endpoint.
    store_permits: Semaphore,
    /// Shared cooldown for `429 Too Many Requests` on read operations so
    /// upload rate limits do not stall fetches on the task critical path.
    read_rate_limit: RateLimit,
    /// Shared cooldown for `429 Too Many Requests` on store operations.
    store_rate_limit: RateLimit,
    /// Circuit breaker that short-circuits read requests (fetch and download)
    /// during sustained outages. Kept separate from stores so store failures
    /// do not block the task-critical read path.
    read_outage: OutageBreaker,
    /// Circuit breaker that short-circuits store requests during sustained
    /// outages. Kept separate from reads so successful reads cannot reset
    /// consecutive store failures.
    store_outage: OutageBreaker,
    retry: RetryConfig,
}

impl RemoteEndpoint {
    fn new(
        remote_config: &ResolvedRemoteCacheConfig,
        retry: RetryConfig,
        tls: &TlsConfig,
    ) -> Result<Self, vt_remote_cache::Error> {
        let headers = build_headers(&remote_config.headers)?;
        let client =
            Client::new(&remote_config.url, build_auth(&remote_config.auth), headers, tls)?;
        Ok(Self {
            client,
            fetch_permits: Semaphore::new(MAX_CONCURRENT_FETCHES),
            store_permits: Semaphore::new(MAX_CONCURRENT_STORES),
            read_rate_limit: RateLimit::default(),
            store_rate_limit: RateLimit::default(),
            read_outage: OutageBreaker::new(retry.outage_threshold, retry.outage_cooldown),
            store_outage: OutageBreaker::new(retry.outage_threshold, retry.outage_cooldown),
            retry,
        })
    }

    /// Fetch the entries stored under `key` in the partitions `accept`
    /// names: those of the first name first, newest first within a
    /// partition. None when the server has no such entry. Stops when
    /// `cancel_token` is cancelled.
    pub(super) async fn fetch(
        &self,
        key: &Digest,
        accept: &[Partition],
        cancel_token: &CancellationToken,
    ) -> Result<Vec<Entry>, ReadError> {
        let permit = cancel_token
            .run_until_cancelled(self.fetch_permits.acquire())
            .await
            .ok_or(ReadError::Cancelled)?
            .expect("fetch semaphore is never closed");
        let fetched = retry::run(
            "fetch",
            self.retry.read,
            &self.read_rate_limit,
            &self.read_outage,
            cancel_token,
            || async {
                cancel_token
                    .run_until_cancelled(self.client.fetch(key.as_bytes(), accept))
                    .await
                    .ok_or(ReadError::Cancelled)?
                    .map_err(ReadError::Fetch)
            },
        )
        .await;
        drop(permit);
        Ok(match fetched? {
            Some(Fetched::Exact { entries }) => entries,
            // A server that still associates keys answers a miss with the
            // key last stored for the empty `secondary_key`.
            Some(Fetched::Fallback { .. }) | None => Vec::new(),
        })
    }

    async fn download_checked(
        &self,
        blob_id: &str,
        files: &Arc<[RelativePathBuf]>,
        path: &AbsolutePath,
        cancel_token: &CancellationToken,
    ) -> Result<(), ReadError> {
        // Do not wrap `download_once` in `run_until_cancelled`: `download_once`
        // handles `cancel_token` itself so it always joins the blocking archive
        // check task and closes the `.tmp` file handle before returning.
        retry::run(
            "download",
            self.retry.read,
            &self.read_rate_limit,
            &self.read_outage,
            cancel_token,
            || download_once(&self.client, blob_id, files, path, cancel_token),
        )
        .await
    }

    /// The protocol version the server implements, going by its answers so
    /// far. `None` before the first.
    pub(super) fn server_protocol(&self) -> Option<u32> {
        self.client.server_protocol()
    }

    /// Add an entry holding `value`, with `blob` as its blob, to the entries
    /// stored under `key`. The server puts it in the partition that the
    /// run's credentials earn.
    pub(super) async fn store(
        &self,
        key: &Digest,
        value: &[u8],
        blob: StoreBlob<'_>,
    ) -> Result<(), UploadError> {
        let queue_start = Instant::now();
        let permit = self.store_permits.acquire().await.expect("store semaphore is never closed");
        let queued = queue_start.elapsed();
        if !queued.is_zero() {
            tracing::debug!(?queued, "acquired remote cache upload slot");
        }
        let never_cancel = CancellationToken::new();
        let result = retry::run(
            "store",
            self.retry.store,
            &self.store_rate_limit,
            &self.store_outage,
            &never_cancel,
            || async {
                self.client.store(key.as_bytes(), value, blob).await.map_err(UploadError::Remote)
            },
        )
        .await;
        drop(permit);
        result
    }
}

/// Remote cache clients, each created when its endpoint is first used with
/// its auth.
#[derive(Debug)]
pub struct RemoteClients {
    clients: Mutex<FxHashMap<ClientKey, Arc<RemoteEndpoint>>>,
    retry: RetryConfig,
    /// Resolved when the first client is created.
    tls: LazyLock<TlsConfig, Box<dyn FnOnce() -> TlsConfig + Send>>,
}

impl Default for RemoteClients {
    fn default() -> Self {
        Self::with_retry(RetryConfig::DEFAULT)
    }
}

impl RemoteClients {
    /// Clients that skip backoff between retries if `no_backoff` is set.
    /// `tls` is called once, when the first client is created.
    pub(super) fn new(no_backoff: bool, tls: impl FnOnce() -> TlsConfig + Send + 'static) -> Self {
        let retry = if no_backoff { RetryConfig::NO_BACKOFF } else { RetryConfig::DEFAULT };
        Self { tls: LazyLock::new(Box::new(tls)), ..Self::with_retry(retry) }
    }

    fn with_retry(retry: RetryConfig) -> Self {
        Self {
            clients: Mutex::new(FxHashMap::default()),
            retry,
            tls: LazyLock::new(Box::new(TlsConfig::default)),
        }
    }

    /// The client for the remote cache that `remote_config` configures.
    pub(super) fn endpoint(
        &self,
        remote_config: &ResolvedRemoteCacheConfig,
    ) -> Result<Arc<RemoteEndpoint>, vt_remote_cache::Error> {
        let key = ClientKey {
            url: Arc::clone(&remote_config.url),
            auth: remote_config.auth.clone(),
            headers: Arc::clone(remote_config.headers.entries_arc()),
        };
        let mut clients = self.clients.lock().unwrap_or_else(PoisonError::into_inner);
        if let Some(endpoint) = clients.get(&key) {
            return Ok(Arc::clone(endpoint));
        }
        let tls = LazyLock::force(&self.tls);
        let endpoint = Arc::new(RemoteEndpoint::new(remote_config, self.retry, tls)?);
        clients.insert(key, Arc::clone(&endpoint));
        drop(clients);
        Ok(endpoint)
    }

    /// The protocol version of the oldest server that answered this run, if
    /// that is below [`PROTOCOL_VERSION`], the one this client speaks.
    pub(super) fn old_server_protocol(&self) -> Option<u32> {
        self.clients
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .values()
            .filter_map(|endpoint| endpoint.server_protocol())
            .min()
            .filter(|version| *version < PROTOCOL_VERSION)
    }
}

impl RemoteEndpoint {
    /// Download the blob `blob_id` to `archive_path` in the local store,
    /// checking as it arrives that it decodes as an output archive and that
    /// it holds `files`, the ones that its result names. It's downloaded to
    /// a `.tmp` file next to it, which is renamed once the check passes and
    /// removed otherwise, such as when `cancel_token` is cancelled.
    pub(super) async fn download_archive(
        &self,
        blob_id: &str,
        files: &Arc<[RelativePathBuf]>,
        archive_path: &AbsolutePath,
        cancel_token: &CancellationToken,
    ) -> Result<(), ReadError> {
        let start = Instant::now();
        let temp_path = temp_archive_path(archive_path).map_err(ReadError::WriteArchive)?;
        let result =
            self.download_checked(blob_id, files, &temp_path, cancel_token).await.and_then(|()| {
                super::place_archive(&temp_path, archive_path).map_err(ReadError::WriteArchive)
            });
        if result.is_err() {
            // Best-effort cleanup: the file may not have been created.
            let _ = std::fs::remove_file(temp_path.as_path());
        }
        tracing::debug!(
            ok = result.is_ok(),
            bytes = result.as_ref().ok().and_then(|&()| archive::file_size(archive_path)),
            elapsed = ?start.elapsed(),
            "downloaded an output archive"
        );
        result
    }
}

/// A new path next to `archive_path` to write the archive to before it takes
/// its name, in a folder created for it. Trimming removes one that a stopped
/// run left behind.
pub(super) fn temp_archive_path(archive_path: &AbsolutePath) -> io::Result<AbsolutePathBuf> {
    let folder = archive_path.parent().ok_or(io::ErrorKind::InvalidInput)?;
    std::fs::create_dir_all(folder.as_path())?;
    Ok(folder.join(vt_str::format!("{}.tmp", uuid::Uuid::new_v4()).as_str()))
}

/// Convert custom headers into a `reqwest` [`HeaderMap`] with every value
/// marked sensitive. Returns `Err(Error::InvalidHeaderValue)` if a manually
/// constructed [`vt_plan::remote_cache::Secret`] contains an invalid HTTP
/// header value.
fn build_headers(headers: &RemoteCacheHeaders) -> Result<HeaderMap, vt_remote_cache::Error> {
    let mut map = HeaderMap::with_capacity(headers.entries().len());
    for (name, value) in headers.entries() {
        let header_name = HttpHeaderName::from_bytes(name.as_str().as_bytes())
            .expect("validated HeaderName must be a valid HTTP header name");
        let mut header_value = HeaderValue::from_str(value.expose())
            .map_err(|_| vt_remote_cache::Error::InvalidHeaderValue(header_name.clone()))?;
        header_value.set_sensitive(true);
        map.insert(header_name, header_value);
    }
    Ok(map)
}

/// The credentials that requests carry for `auth`.
fn build_auth(auth: &RemoteCacheAuth) -> Arc<dyn Auth> {
    match auth {
        RemoteCacheAuth::Anonymous => Arc::new(Anonymous),
        RemoteCacheAuth::GithubOidc(github_oidc) => Arc::new(GithubOidc::new(
            &github_oidc.request_url,
            github_oidc.request_token.expose(),
            &github_oidc.audience,
        )),
    }
}

/// Uploads running in the background. Each keeps running after its task
/// finishes, until [`Self::wait`] waits for all of them.
#[derive(Debug, Default)]
pub(super) struct RemoteUploads {
    tracker: TaskTracker,
    /// Cancelled when the wait is interrupted, which stops the uploads. It
    /// stays cancelled, since the run ends after Ctrl-C.
    cancel: CancellationToken,
}

impl RemoteUploads {
    /// Send `upload` in the background. If it fails or is cancelled, the
    /// error is set in `error`.
    pub(super) fn spawn(
        &self,
        upload: impl Future<Output = Result<(), UploadError>> + Send + 'static,
        error: Arc<OnceLock<UploadError>>,
    ) {
        let cancel = self.cancel.clone();
        // The upload outlives its task, so it carries the task's span.
        self.tracker.spawn(
            async move {
                let start = Instant::now();
                // A cancelled upload sets its error itself, instead of being
                // aborted, so every cancelled upload has one.
                let result = cancel
                    .run_until_cancelled(upload)
                    .await
                    .unwrap_or(Err(UploadError::Interrupted));
                match result {
                    Ok(()) => {
                        tracing::debug!(elapsed = ?start.elapsed(), "remote cache upload finished");
                    }
                    Err(err) => {
                        tracing::debug!(?err, elapsed = ?start.elapsed(), "remote cache upload failed");
                        let _ = error.set(err);
                    }
                }
            }
            .in_current_span(),
        );
    }

    /// The number of uploads still running.
    pub(super) fn pending(&self) -> usize {
        self.tracker.len()
    }

    /// Wait for all uploads to finish. If `interrupt_token` is cancelled
    /// first, or already was, cancel them and wait for them to stop.
    pub(super) async fn wait(&self, interrupt_token: &CancellationToken) {
        let start = Instant::now();
        let pending = self.tracker.len();
        self.tracker.close();
        tokio::select! {
            biased;
            () = self.tracker.wait() => {}
            () = interrupt_token.cancelled() => {
                self.cancel.cancel();
                self.tracker.wait().await;
            }
        }
        if pending > 0 {
            tracing::debug!(
                pending,
                interrupted = interrupt_token.is_cancelled(),
                elapsed = ?start.elapsed(),
                "waited for remote cache uploads"
            );
        }
        self.tracker.reopen();
    }
}

/// Chunks buffered between the download and the archive check.
const CHECK_BUFFER_CHUNKS: usize = 16;

/// Single attempt to download the blob `blob_id` to `path` while streaming it
/// through the archive check on a blocking thread, stopping if `cancel_token`
/// is cancelled. The check takes an archive that decodes and holds `files`.
/// Always waits for the blocking check task to finish so the file handle is
/// closed before the caller removes it or retries.
async fn download_once(
    client: &Client,
    blob_id: &str,
    files: &Arc<[RelativePathBuf]>,
    path: &AbsolutePath,
    cancel_token: &CancellationToken,
) -> Result<(), ReadError> {
    let download = cancel_token
        .run_until_cancelled(client.download(blob_id))
        .await
        .ok_or(ReadError::Cancelled)?
        .map_err(ReadError::Download)?;
    let file = File::create(path.as_path()).map_err(ReadError::WriteArchive)?;
    let (sender, receiver) = mpsc::channel(CHECK_BUFFER_CHUNKS);
    let files = Arc::clone(files);
    let check = tokio::task::spawn_blocking(move || {
        let mut reader = DownloadReader { receiver, chunk: Bytes::new(), file, write_error: None };
        let checked = archive::check_output_archive(&mut reader, &files);
        if let Some(err) = reader.write_error {
            return Err(ReadError::WriteArchive(err));
        }
        checked.map_err(ReadError::CorruptArchive)
    });
    // Cancelling drops the sender, which ends the check.
    let sent = cancel_token.run_until_cancelled(send_chunks(download, sender)).await;
    // Wait for the check even after a network error or cancellation, so the
    // file is closed before the caller removes it or retries.
    let checked = check.await.unwrap_or_else(|err| Err(ReadError::CorruptArchive(err.into())));
    if cancel_token.is_cancelled() {
        return Err(ReadError::Cancelled);
    }
    match sent.ok_or(ReadError::Cancelled)? {
        Ok(()) => checked,
        Err(err) => {
            // Local disk write failures are not transient network drops.
            if let Err(err @ ReadError::WriteArchive(_)) = checked {
                return Err(err);
            }
            Err(ReadError::Download(err))
        }
    }
}

/// Send the blob's chunks through `sender` until the blob ends or the receiver
/// is dropped. The check drops the receiver when it fails, which stops the
/// download without waiting for the next chunk.
async fn send_chunks(
    mut download: Download,
    sender: mpsc::Sender<Bytes>,
) -> Result<(), vt_remote_cache::Error> {
    loop {
        let chunk = tokio::select! {
            chunk = download.chunk() => chunk?,
            () = sender.closed() => break,
        };
        let Some(chunk) = chunk else { break };
        if sender.send(chunk).await.is_err() {
            break;
        }
    }
    Ok(())
}

/// Reads the chunks sent through a channel, in order, until the sender is
/// dropped, and writes each one to `file` as it takes it. Reading blocks, so
/// it's only for blocking threads.
struct DownloadReader {
    receiver: mpsc::Receiver<Bytes>,
    chunk: Bytes,
    file: File,
    /// Why writing to `file` failed. Reading fails after it, and the check's
    /// error is then just a consequence.
    write_error: Option<io::Error>,
}

impl io::Read for DownloadReader {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        while self.chunk.is_empty() {
            let Some(chunk) = self.receiver.blocking_recv() else {
                return Ok(0);
            };
            if let Err(err) = self.file.write_all(&chunk) {
                self.write_error = Some(err);
                return Err(io::ErrorKind::Other.into());
            }
            self.chunk = chunk;
        }
        let len = buf.len().min(self.chunk.len());
        buf[..len].copy_from_slice(&self.chunk.split_to(len));
        Ok(len)
    }
}

/// The zstd level values are compressed at: the default, as for output
/// archives. A value is compressed when its task finishes, and this level
/// shrinks even the largest about 7x in milliseconds. Higher levels shrink
/// values only about a fifth more, at several times the cost.
const VALUE_COMPRESSION_LEVEL: i32 = zstd::DEFAULT_COMPRESSION_LEVEL;

/// The most bytes a value may take before compression. Values are at most a
/// few MB, so this only stops a value from a broken or hostile server, such as
/// a zstd bomb, from exhausting memory. Larger values aren't uploaded, since
/// no client would read them back.
const MAX_VALUE_SIZE: u64 = 32 << 20;

/// Compress an encoded record as the remote cache and the local store's
/// `selectors` table hold it.
pub(super) fn compress_record<T>(record: &T) -> Result<Vec<u8>, UploadError>
where
    T: SchemaWrite<TaskCacheConfig, Src = T>,
{
    let serialized = serialize_cache(record)?;
    if u64::try_from(serialized.len()).map_or(true, |len| len > MAX_VALUE_SIZE) {
        return Err(UploadError::TooLarge);
    }
    zstd::bulk::compress(&serialized, VALUE_COMPRESSION_LEVEL).map_err(UploadError::Compress)
}

/// Decode a record that [`compress_record`] compressed. It's decompressed
/// through a reader that stops after [`MAX_VALUE_SIZE`] bytes, whatever size
/// its frame declares.
pub(super) fn decompress_record<T>(bytes: &[u8]) -> Result<T, DecodeValueError>
where
    T: SchemaReadOwned<TaskCacheConfig, Dst = T>,
{
    let decoder = zstd::Decoder::with_buffer(bytes).map_err(DecodeValueError::Decompress)?;
    let mut reader = decoder.take(MAX_VALUE_SIZE + 1);
    let mut decompressed = Vec::new();
    reader.read_to_end(&mut decompressed).map_err(DecodeValueError::Decompress)?;
    if reader.limit() == 0 {
        return Err(DecodeValueError::TooLarge);
    }
    deserialize_cache(&decompressed).map_err(DecodeValueError::Decode)
}

/// A result as the remote cache holds it: a [`CacheEntryValue`] without the
/// list of files that matched the input globs.
///
/// The result's key covers those files through the pre-run fingerprint, so a
/// run that finds the result matched the same ones. The list would cost every
/// reader a few bytes for each file a glob matches, whether the task reads
/// the file or not.
#[derive(Debug, SchemaWrite, SchemaRead)]
pub(super) struct RemoteValue {
    pub post_run_fingerprint: PostRunFingerprint,
    pub std_outputs: Arc<[StdOutput]>,
    pub duration: Duration,
    /// As [`CacheEntryValue::output_archive`], in the store of the run that
    /// stored the result. A reader only takes from it whether the result has
    /// an archive.
    pub output_archive: Option<Str>,
    /// As [`CacheEntryValue::output_files`]: a reader checks the result
    /// against its worktree by it, before it downloads the archive.
    pub output_files: Vec<RelativePathBuf>,
    /// As [`CacheEntryValue::left_in_place`]: a reader takes the result only
    /// where each of these files is there with this content.
    pub left_in_place: BTreeMap<RelativePathBuf, u64>,
    /// As [`CacheEntryValue::told`]: what the result's run did to the
    /// outputs that the task's configurations had in the tree it ran in. A
    /// reader's hit does the same to the ones in its own tree.
    pub told: Told,
    /// As [`CacheEntryValue::state`]: a reader takes the result only where
    /// each state file that its archive lacks is as the run left it, or
    /// missing.
    pub state: BTreeMap<RelativePathBuf, StateFile>,
    /// As [`CacheEntryValue::bound`]. A run stores no such result in a
    /// remote cache, and a reader treats one as the local store does.
    pub bound: bool,
    pub origin: Origin,
}

impl RemoteValue {
    /// The result with `globbed_inputs`, the files matching the input globs
    /// of the execution that found it.
    pub(super) fn into_value(
        self,
        globbed_inputs: BTreeMap<RelativePathBuf, u64>,
    ) -> CacheEntryValue {
        let Self {
            post_run_fingerprint,
            std_outputs,
            duration,
            output_archive,
            output_files,
            left_in_place,
            told,
            state,
            bound,
            origin,
        } = self;
        CacheEntryValue {
            post_run_fingerprint,
            std_outputs,
            duration,
            globbed_inputs,
            output_archive,
            output_files,
            left_in_place,
            told,
            state,
            bound,
            origin,
        }
    }
}

/// Encode a result as it's stored in the remote cache: without the files
/// that matched its input globs.
pub(super) fn encode_value(value: CacheEntryValue) -> Result<Vec<u8>, UploadError> {
    let CacheEntryValue {
        post_run_fingerprint,
        std_outputs,
        duration,
        globbed_inputs: _,
        output_archive,
        output_files,
        left_in_place,
        told,
        state,
        bound,
        origin,
    } = value;
    compress_record(&RemoteValue {
        post_run_fingerprint,
        std_outputs,
        duration,
        output_archive,
        output_files,
        left_in_place,
        told,
        state,
        bound,
        origin,
    })
}

/// Decode a result stored in the remote cache.
pub(super) fn decode_value(bytes: &[u8]) -> Result<RemoteValue, DecodeValueError> {
    decompress_record(bytes)
}

/// The largest compressed selector that an index entry carries, in bytes:
/// about 250 paths. A lookup reads such a selector with the list that names
/// it, and saves the round trip that fetches a selector's own record.
///
/// A list holds up to 8 entries of each partition and a lookup reads 3 lists, so
/// the bound keeps what a lookup downloads again on each run small. A reader
/// takes a carried selector of any size, so a later version can change the
/// bound without changing the record.
pub(super) const INLINE_SELECTOR_MAX: usize = 2 << 10;

/// One entry of a lineage's list for a weak fingerprint: a selector that a
/// run of that lineage recorded.
#[derive(Debug, Clone, PartialEq, Eq, SchemaWrite, SchemaRead)]
pub(super) struct IndexEntry {
    pub selector: Digest,
    /// When the entry was stored, in seconds since the Unix epoch. The
    /// client stores a fresh entry once the newest is half the retention old.
    pub created: i64,
    /// The compressed selector, when it is at most [`INLINE_SELECTOR_MAX`]
    /// bytes. A larger one has a record of its own, under its digest.
    pub inline: Option<Vec<u8>>,
}

impl IndexEntry {
    /// The entry that lists `selector`, whose digest is `digest`, from
    /// `created` on. It carries the selector when that is small enough.
    pub(super) fn new(digest: Digest, selector: &[u8], created: i64) -> Self {
        let inline = (selector.len() <= INLINE_SELECTOR_MAX).then(|| selector.to_vec());
        Self { selector: digest, created, inline }
    }

    pub(super) fn encode(&self) -> Result<Vec<u8>, UploadError> {
        Ok(serialize_cache(self)?)
    }

    /// The entries of a fetched list that decode, in the order of the
    /// partitions the fetch named and newest first within one.
    pub(super) fn decode_all(entries: &[Entry]) -> Vec<ListedEntry> {
        let decode = |entry: &Entry| {
            let Self { selector, created, inline } = deserialize_cache(&entry.value).ok()?;
            Some(ListedEntry { selector, created, inline, partition: entry.class.clone() })
        };
        entries.iter().filter_map(decode).collect()
    }
}

/// An [`IndexEntry`] as a lookup read it: with the partition that holds it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct ListedEntry {
    pub selector: Digest,
    pub created: i64,
    pub inline: Option<Vec<u8>>,
    /// The partition the server keeps the entry in: whose run stored it.
    /// `None` from a server that states none.
    pub partition: Option<Partition>,
}

/// What one run of a lineage did, for explaining a miss on a machine that
/// has no run of its own to compare with.
#[derive(Debug, Clone, PartialEq, Eq, SchemaWrite, SchemaRead, Serialize)]
pub(super) struct Manifest {
    /// When the run ended, in seconds since the Unix epoch.
    pub created: i64,
    pub tasks: Vec<ManifestTask>,
}

/// One task of a run manifest.
#[derive(Debug, Clone, PartialEq, Eq, SchemaWrite, SchemaRead, Serialize)]
pub(super) struct ManifestTask {
    /// The encoded task identity.
    pub task: Vec<u8>,
    /// The encoded `CacheEntryKey`: the run's weak-fingerprint fields.
    pub key: Vec<u8>,
    /// The run's pre-run fingerprint. With an equal `key`, another one says
    /// that the files matching the task's input globs changed.
    pub pre_run: Digest,
    pub selector: Digest,
    pub strong: Digest,
}

#[cfg(test)]
mod tests {
    use std::{
        net::TcpListener,
        sync::atomic::{AtomicUsize, Ordering},
        time::Duration,
    };

    use tokio::sync::oneshot;
    use vt_plan::remote_cache::{GithubOidcAuth, RemoteCacheAccess, Secret};
    use vt_str::Str;

    use super::{super::owned::Fate, retry::RetryPolicy, *};
    use crate::session::execute::selector::Selector;

    /// Zero-delay retry config with production attempt counts so tests
    /// exercise the full retry loop without sleeping.
    const FAST_RETRY: RetryConfig = RetryConfig::NO_BACKOFF;

    /// Single-attempt retry config for tests that expect immediate failure.
    const NO_RETRY: RetryConfig = RetryConfig {
        read: RetryPolicy { max_retries: 0, ..FAST_RETRY.read },
        store: RetryPolicy { max_retries: 0, ..FAST_RETRY.store },
        ..FAST_RETRY
    };

    /// The key the tests fetch and store under.
    fn key() -> Digest {
        Digest::from_slice(&[7; Digest::LEN]).unwrap()
    }

    /// Where the tests download an archive to, in the store folder `dir`.
    fn archive_path(dir: &AbsolutePath) -> AbsolutePathBuf {
        dir.join("archives/07/archive.tar.zst")
    }

    /// The number of files next to [`archive_path`], or 0 without its folder.
    fn archive_files(dir: &AbsolutePath) -> usize {
        let folder = dir.join("archives/07");
        std::fs::read_dir(folder.as_path()).map_or(0, Iterator::count)
    }

    #[test]
    fn selector_round_trips() {
        let selector = Selector::default();
        let encoded = compress_record(&selector).unwrap();
        assert_eq!(decompress_record::<Selector>(&encoded).unwrap(), selector);
    }

    /// A result in the remote cache goes without the files that matched its
    /// input globs, and the reader fills them in from its workspace. It
    /// keeps the files its run left in place and its state files, which the
    /// reader checks, and what its run did to the outputs that the task's
    /// configurations had in its tree, which the reader's hit does too.
    #[test]
    fn a_remote_result_leaves_out_the_matched_files() {
        let files = |count: u64| -> BTreeMap<RelativePathBuf, u64> {
            (0..count)
                .map(|index| {
                    let path = vt_str::format!("src/components/file-{index}.tsx");
                    (RelativePathBuf::new(path.as_str()).unwrap(), index)
                })
                .collect()
        };
        let told = || -> Told {
            let path = |path| RelativePathBuf::new(path).unwrap();
            Told {
                emptied: [path("dist"), path("dist/assets")].into(),
                files: [(path("site/a.txt"), Fate::Removed), (path("site/b.txt"), Fate::Left)]
                    .into(),
            }
        };
        let state = || -> BTreeMap<RelativePathBuf, StateFile> {
            let file = |path| RelativePathBuf::new(path).unwrap();
            [
                (file("tsconfig.tsbuildinfo"), StateFile { hash: Some(9), archived: true }),
                (file(".eslintcache"), StateFile { hash: None, archived: false }),
            ]
            .into()
        };
        let output_files = || -> Vec<RelativePathBuf> {
            ["dist/a.js", "dist/b.js"].map(|path| RelativePathBuf::new(path).unwrap()).into()
        };
        let result = |globbed_inputs| CacheEntryValue {
            post_run_fingerprint: PostRunFingerprint::default(),
            std_outputs: Arc::new([]),
            duration: Duration::from_millis(7),
            globbed_inputs,
            output_archive: Some(Str::from("archives/ab/result.tar.zst")),
            output_files: output_files(),
            left_in_place: files(3),
            told: told(),
            state: state(),
            bound: true,
            origin: Origin::unknown(),
        };
        let encoded = encode_value(result(files(1000))).unwrap();
        assert_eq!(encoded, encode_value(result(BTreeMap::new())).unwrap());

        let decoded = decode_value(&encoded).unwrap().into_value(files(2));
        assert_eq!(decoded.globbed_inputs, files(2));
        assert_eq!(decoded.left_in_place, files(3));
        assert_eq!(decoded.told, told());
        assert_eq!(decoded.state, state());
        assert!(decoded.bound);
        assert_eq!(decoded.duration, Duration::from_millis(7));
        assert_eq!(decoded.output_archive.as_deref(), Some("archives/ab/result.tar.zst"));
        assert_eq!(decoded.output_files, output_files());
    }

    #[test]
    fn record_that_is_not_zstd_is_corrupt() {
        let encoded = compress_record(&Selector::default()).unwrap();
        let truncated = encoded[..encoded.len() - 1].to_vec();
        let trailing = [encoded.as_slice(), b"\0"].concat();
        for bytes in [b"not a record".to_vec(), truncated, trailing] {
            let error = decompress_record::<Selector>(&bytes).unwrap_err();
            assert!(matches!(error, DecodeValueError::Decompress(_)), "{error:?}");
        }
    }

    #[test]
    fn compressed_bytes_that_are_not_the_record_are_corrupt() {
        let mut trailing = serialize_cache(&Selector::default()).unwrap();
        trailing.push(0);
        for bytes in [b"not a record".as_slice(), &trailing] {
            let compressed = zstd::bulk::compress(bytes, VALUE_COMPRESSION_LEVEL).unwrap();
            let error = decompress_record::<Selector>(&compressed).unwrap_err();
            assert!(matches!(error, DecodeValueError::Decode(_)), "{error:?}");
        }
    }

    #[test]
    fn record_past_the_limit_is_not_stored_and_reads_as_corrupt() {
        let content = vec![b'a'; usize::try_from(MAX_VALUE_SIZE).unwrap() + 1];
        assert!(matches!(compress_record(&content), Err(UploadError::TooLarge)));
        // As a broken server could send it. It would decode if it weren't too
        // large.
        let compressed =
            zstd::bulk::compress(&serialize_cache(&content).unwrap(), VALUE_COMPRESSION_LEVEL)
                .unwrap();
        let error = decompress_record::<Vec<u8>>(&compressed).unwrap_err();
        assert!(matches!(error, DecodeValueError::TooLarge), "{error:?}");
    }

    /// An index entry carries a selector up to the bound, and names a larger
    /// one by its digest alone.
    #[test]
    fn an_index_entry_carries_a_small_selector() {
        let small = vec![1; INLINE_SELECTOR_MAX];
        let entry = IndexEntry::new(key(), &small, 42);
        assert_eq!(entry.inline.as_deref(), Some(small.as_slice()));
        // A decoded entry keeps the partition the server states for it.
        let partition = Some(Partition::Shared("feature".into()));
        let stored =
            [Entry { value: entry.encode().unwrap(), blob_id: None, class: partition.clone() }];
        let IndexEntry { selector, created, inline } = entry;
        assert_eq!(
            IndexEntry::decode_all(&stored),
            [ListedEntry { selector, created, inline, partition }]
        );

        let large = vec![1; INLINE_SELECTOR_MAX + 1];
        assert_eq!(IndexEntry::new(key(), &large, 42).inline, None);
    }

    /// A lineage's list holds entries that any writer stored. One that
    /// doesn't decode is skipped, and the rest still lead to their selectors.
    #[test]
    fn index_entries_that_do_not_decode_are_skipped() {
        let entry = IndexEntry { selector: key(), created: 42, inline: Some(b"selector".to_vec()) };
        let entries = [
            Entry { value: b"not an entry".to_vec(), blob_id: None, class: None },
            Entry { value: entry.encode().unwrap(), blob_id: None, class: None },
        ];
        let IndexEntry { selector, created, inline } = entry;
        assert_eq!(
            IndexEntry::decode_all(&entries),
            [ListedEntry { selector, created, inline, partition: None }]
        );
    }

    #[test]
    fn manifest_round_trips() {
        let manifest = Manifest {
            created: 7,
            tasks: vec![ManifestTask {
                task: b"task".to_vec(),
                key: b"key".to_vec(),
                pre_run: key(),
                selector: key(),
                strong: key(),
            }],
        };
        let encoded = compress_record(&manifest).unwrap();
        assert_eq!(decompress_record::<Manifest>(&encoded).unwrap(), manifest);
    }

    /// A `read-write` remote cache at `url` without credentials.
    fn anonymous(url: &str) -> ResolvedRemoteCacheConfig {
        ResolvedRemoteCacheConfig {
            access: RemoteCacheAccess::ReadWrite,
            url: Arc::from(url),
            auth: RemoteCacheAuth::Anonymous,
            headers: vt_plan::remote_cache::RemoteCacheHeaders::default(),
        }
    }

    /// Serve one request on a loopback endpoint: once the request head
    /// arrives, write `response`, then send nothing more and keep the
    /// connection open until the client closes it. Returns the remote cache
    /// there and a receiver that resolves once `response` is written.
    fn serve_stalled(
        response: &'static [u8],
    ) -> (ResolvedRemoteCacheConfig, oneshot::Receiver<()>) {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let remote_config =
            anonymous(&vt_str::format!("http://{}/projects/test", listener.local_addr().unwrap()));
        let (responded_sender, responded) = oneshot::channel();
        std::thread::spawn(move || {
            let (mut stream, _) = listener.accept().unwrap();
            let mut request = Vec::new();
            let mut buf = [0; 1024];
            while !request.windows(4).any(|window| window == b"\r\n\r\n") {
                let n = stream.read(&mut buf).unwrap();
                assert_ne!(n, 0, "connection closed before the request head ended");
                request.extend_from_slice(&buf[..n]);
            }
            stream.write_all(response).unwrap();
            let _ = responded_sender.send(());
            while stream.read(&mut buf).is_ok_and(|n| n > 0) {}
        });
        (remote_config, responded)
    }

    #[tokio::test]
    async fn failed_archive_check_stops_the_download() {
        // The response announces more than it sends, so only the failed check
        // can end the download.
        let (remote_config, _) =
            serve_stalled(b"HTTP/1.1 200 OK\r\ncontent-length: 1000\r\n\r\nnot an archive");
        let dir = tempfile::tempdir().unwrap();
        let cache_dir = AbsolutePathBuf::new(dir.path().to_path_buf()).unwrap();

        let error = RemoteClients::default()
            .endpoint(&remote_config)
            .unwrap()
            .download_archive(
                "1",
                &no_files(),
                &archive_path(&cache_dir),
                &CancellationToken::new(),
            )
            .await
            .unwrap_err();
        assert!(matches!(error, ReadError::CorruptArchive(_)), "{error:?}");
        assert_eq!(archive_files(&cache_dir), 0);
    }

    /// A lookup takes a remote result by the files that the result names,
    /// before it downloads the archive. An archive with other files isn't
    /// that result's, so it doesn't enter the local store.
    #[tokio::test]
    async fn an_archive_with_other_files_than_its_result_names_is_corrupt() {
        let archive_bytes = build_valid_archive();
        let named = |paths: &[&str]| -> Arc<[RelativePathBuf]> {
            paths.iter().map(|path| RelativePathBuf::new(*path).unwrap()).collect()
        };
        for (files, taken) in [
            (named(&["dist/out.txt"]), true),
            (named(&[]), false),
            (named(&["dist/other.txt"]), false),
            (named(&["dist/out.txt", "dist/other.txt"]), false),
        ] {
            let listener = TcpListener::bind("127.0.0.1:0").unwrap();
            let remote_config = anonymous(&vt_str::format!(
                "http://{}/projects/test",
                listener.local_addr().unwrap()
            ));
            let body = archive_bytes.clone();
            let server =
                std::thread::spawn(move || serve_once(&listener, "HTTP/1.1 200 OK", &body));
            let dir = tempfile::tempdir().unwrap();
            let cache_dir = AbsolutePathBuf::new(dir.path().to_path_buf()).unwrap();
            let downloaded = RemoteClients::default()
                .endpoint(&remote_config)
                .unwrap()
                .download_archive("1", &files, &archive_path(&cache_dir), &CancellationToken::new())
                .await;
            server.join().unwrap();
            if taken {
                downloaded.unwrap();
                assert_eq!(archive_files(&cache_dir), 1);
            } else {
                let error = downloaded.unwrap_err();
                assert!(matches!(error, ReadError::CorruptArchive(_)), "{error:?}");
                assert_eq!(archive_files(&cache_dir), 0);
            }
        }
    }

    #[tokio::test]
    async fn cancelling_stops_a_fetch() {
        let (remote_config, requested) = serve_stalled(b"");
        let cancel_token = CancellationToken::new();
        let key = key();
        let accept = both();

        let endpoint = RemoteClients::default().endpoint(&remote_config).unwrap();
        let fetch = endpoint.fetch(&key, &accept, &cancel_token);
        let (fetched, ()) = tokio::join!(fetch, async {
            requested.await.unwrap();
            cancel_token.cancel();
        });
        assert!(matches!(fetched, Err(ReadError::Cancelled)), "{fetched:?}");
    }

    #[tokio::test]
    async fn cancelling_stops_a_download_and_removes_it() {
        // The response announces a body that never arrives, so only
        // cancelling can end the download.
        let (remote_config, responded) =
            serve_stalled(b"HTTP/1.1 200 OK\r\ncontent-length: 1000\r\n\r\n");
        let cancel_token = CancellationToken::new();
        let dir = tempfile::tempdir().unwrap();
        let cache_dir = AbsolutePathBuf::new(dir.path().to_path_buf()).unwrap();

        let endpoint = RemoteClients::default().endpoint(&remote_config).unwrap();
        let archive_path = archive_path(&cache_dir);
        let files = no_files();
        let download = endpoint.download_archive("1", &files, &archive_path, &cancel_token);
        let (downloaded, ()) = tokio::join!(download, async {
            responded.await.unwrap();
            // Cancel once the `.tmp` file exists, so the download has started
            // writing it.
            while archive_files(&cache_dir) == 0 {
                tokio::task::yield_now().await;
            }
            cancel_token.cancel();
        });
        assert!(matches!(downloaded, Err(ReadError::Cancelled)), "{downloaded:?}");
        assert_eq!(archive_files(&cache_dir), 0);
    }

    /// Store a small record without a blob in the remote cache that
    /// `remote_config` configures. Nothing is sent until the returned future
    /// is polled.
    fn store_record(
        clients: &RemoteClients,
        remote_config: &ResolvedRemoteCacheConfig,
    ) -> impl Future<Output = Result<(), UploadError>> + Send + use<> {
        let endpoint = clients.endpoint(remote_config).unwrap();
        async move { endpoint.store(&key(), b"value", StoreBlob::None).await }
    }

    fn upload_error(error: &OnceLock<UploadError>) -> Option<Str> {
        error.get().map(|error| vt_str::format!("{error}"))
    }

    #[test]
    fn an_invalid_endpoint_has_no_client() {
        let remote_config = anonymous("cache.example/projects/test");
        let Err(error) = RemoteClients::default().endpoint(&remote_config) else {
            panic!("an invalid endpoint should fail");
        };
        assert!(matches!(error, vt_remote_cache::Error::InvalidEndpoint(_)), "{error:?}");
    }

    #[tokio::test]
    async fn failed_upload_sets_its_error() {
        let (error_status, _) =
            serve_stalled(b"HTTP/1.1 403 Forbidden\r\ncontent-length: 0\r\n\r\n");
        // Nothing can listen on port 0.
        let unreachable = anonymous("http://127.0.0.1:0/projects/test");
        let github_oidc_unavailable = ResolvedRemoteCacheConfig {
            auth: RemoteCacheAuth::GithubOidc(GithubOidcAuth {
                request_url: Arc::from("http://127.0.0.1:0/token"),
                request_token: Secret::new(Arc::from("request-token")),
                audience: Arc::from("http://127.0.0.1:0/projects/test"),
            }),
            ..unreachable.clone()
        };
        let clients = RemoteClients::with_retry(NO_RETRY);
        let uploads = RemoteUploads::default();

        for (remote_config, message) in [
            (error_status, "HTTP status 403"),
            (unreachable, "network error"),
            (github_oidc_unavailable, "failed to authenticate"),
        ] {
            let error = Arc::new(OnceLock::new());
            uploads.spawn(store_record(&clients, &remote_config), Arc::clone(&error));
            uploads.wait(&CancellationToken::new()).await;
            assert_eq!(uploads.pending(), 0);
            assert_eq!(upload_error(&error).as_deref(), Some(message));
        }
    }

    /// Read one complete HTTP/1.1 request (head + `Content-Length` body) from
    /// `listener`, write `raw_response`, and return the raw request bytes.
    fn serve_raw_once(listener: &TcpListener, raw_response: &[u8]) -> Vec<u8> {
        let (mut stream, _) = listener.accept().unwrap();
        let mut request = Vec::new();
        let mut buf = [0; 4096];
        let header_end = loop {
            let n = stream.read(&mut buf).unwrap();
            assert_ne!(n, 0, "connection closed before the request head ended");
            request.extend_from_slice(&buf[..n]);
            if let Some(pos) = request.windows(4).position(|window| window == b"\r\n\r\n") {
                break pos + 4;
            }
        };
        let content_length: usize = std::str::from_utf8(&request[..header_end])
            .unwrap()
            .lines()
            .find_map(|line| {
                let (name, value) = line.split_once(':')?;
                name.eq_ignore_ascii_case("content-length").then(|| value.trim().parse().unwrap())
            })
            .unwrap_or(0);
        while request.len() < header_end + content_length {
            let n = stream.read(&mut buf).unwrap();
            assert_ne!(n, 0, "connection closed before the request body ended");
            request.extend_from_slice(&buf[..n]);
        }
        stream.write_all(raw_response).unwrap();
        request
    }

    fn serve_once(listener: &TcpListener, status_line: &str, body: &[u8]) -> Vec<u8> {
        let head = vt_str::format!(
            "{status_line}\r\nconnection: close\r\ncontent-length: {}\r\n\r\n",
            body.len()
        );
        serve_raw_once(listener, &[head.as_bytes(), body].concat())
    }

    fn no_request_waiting(listener: &TcpListener) -> bool {
        listener.set_nonblocking(true).unwrap();
        let none = matches!(listener.accept(), Err(err) if err.kind() == io::ErrorKind::WouldBlock);
        listener.set_nonblocking(false).unwrap();
        none
    }

    fn contains(haystack: &[u8], needle: &[u8]) -> bool {
        haystack.windows(needle.len()).any(|window| window == needle)
    }

    /// The files of a result that names none.
    fn no_files() -> Arc<[RelativePathBuf]> {
        Arc::new([])
    }

    /// An archive that holds `dist/out.txt`.
    fn build_valid_archive() -> Vec<u8> {
        let payload = vec![b'x'; 4096];
        let mut encoder = zstd::Encoder::new(Vec::new(), zstd::DEFAULT_COMPRESSION_LEVEL).unwrap();
        {
            let mut tar = tar::Builder::new(&mut encoder);
            let mut header = tar::Header::new_gnu();
            header.set_size(u64::try_from(payload.len()).unwrap());
            header.set_mode(0o644);
            header.set_cksum();
            tar.append_data(&mut header, "dist/out.txt", payload.as_slice()).unwrap();
            tar.finish().unwrap();
        }
        encoder.finish().unwrap()
    }

    /// What a pull request of `feature` names: `protected` and the partition
    /// of its branch.
    fn both() -> [Partition; 2] {
        [Partition::Protected, Partition::Shared("feature".into())]
    }

    /// A version 1 server refuses a fetch that names partitions. It gets the
    /// fetch again with an empty `secondary_key` and no names, without a
    /// retry's backoff. Its `fallback` answer is a miss, and its entries
    /// state no partition.
    #[tokio::test]
    async fn a_version_1_server_gets_an_empty_secondary_key_and_its_fallback_is_a_miss() {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let remote_config =
            anonymous(&vt_str::format!("http://{}/projects/test", listener.local_addr().unwrap()));
        let server = std::thread::spawn(move || {
            let refused = serve_once(&listener, "HTTP/1.1 400 Bad Request", b"Invalid CBOR body");
            // {"kind": "fallback", "key": h'6b'}
            let fallback =
                serve_once(&listener, "HTTP/1.1 200 OK", b"\xa2\x64kind\x68fallback\x63key\x41k");
            // {"kind": "exact", "entries": [{"value": h'76', "blob_id": null}]}
            let exact = serve_once(
                &listener,
                "HTTP/1.1 200 OK",
                b"\xa2\x64kind\x65exact\x67entries\x81\xa2\x65value\x41v\x67blob_id\xf6",
            );
            (refused, fallback, exact)
        });

        let endpoint = RemoteClients::with_retry(NO_RETRY).endpoint(&remote_config).unwrap();
        assert_eq!(endpoint.fetch(&key(), &both(), &CancellationToken::new()).await.unwrap(), []);
        assert_eq!(endpoint.server_protocol(), Some(1));
        assert_eq!(
            endpoint.fetch(&key(), &both(), &CancellationToken::new()).await.unwrap(),
            [Entry { value: b"v".to_vec(), blob_id: None, class: None }]
        );
        let (refused, fallback, exact) = server.join().unwrap();
        assert!(refused.ends_with(b"\x66accept\x82\x69protected\x6eshared:feature"));
        for request in [fallback, exact] {
            assert!(contains(
                &request,
                &[b"\x63key\x58\x20".as_slice(), key().as_bytes()].concat()
            ));
            assert!(request.ends_with(b"\x6dsecondary_key\x40"));
        }
    }

    /// A run knows a server as old from the first answer without a protocol
    /// version, and a server that states the version this client speaks
    /// isn't one.
    #[tokio::test]
    async fn a_server_that_states_no_protocol_version_is_old() {
        let old = TcpListener::bind("127.0.0.1:0").unwrap();
        let current = TcpListener::bind("127.0.0.1:0").unwrap();
        let old_config =
            anonymous(&vt_str::format!("http://{}/projects/test", old.local_addr().unwrap()));
        let current_config =
            anonymous(&vt_str::format!("http://{}/projects/test", current.local_addr().unwrap()));
        let server = std::thread::spawn(move || {
            serve_raw_once(
                &current,
                b"HTTP/1.1 404 Not Found\r\nvp-remote-cache-protocol: 2\r\nconnection: close\r\ncontent-length: 0\r\n\r\n",
            );
            serve_once(&old, "HTTP/1.1 404 Not Found", b"");
        });

        let clients = RemoteClients::with_retry(NO_RETRY);
        assert_eq!(clients.old_server_protocol(), None);
        let endpoint = clients.endpoint(&current_config).unwrap();
        assert_eq!(endpoint.fetch(&key(), &both(), &CancellationToken::new()).await.unwrap(), []);
        assert_eq!(clients.old_server_protocol(), None);
        let endpoint = clients.endpoint(&old_config).unwrap();
        assert_eq!(endpoint.fetch(&key(), &both(), &CancellationToken::new()).await.unwrap(), []);
        assert_eq!(clients.old_server_protocol(), Some(1));
        server.join().unwrap();
    }

    #[tokio::test]
    async fn fetch_retries_transient_statuses_and_network_errors() {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let remote_config =
            anonymous(&vt_str::format!("http://{}/projects/test", listener.local_addr().unwrap()));
        let server = std::thread::spawn(move || {
            // Attempt 1: 503 with Retry-After: 60 (must not stall or fail).
            serve_raw_once(
                &listener,
                b"HTTP/1.1 503 Service Unavailable\r\nretry-after: 60\r\nconnection: close\r\ncontent-length: 39\r\n\r\nService unavailable (concurrency_limit)",
            );
            // Attempt 2: connection dropped mid-response (network error).
            serve_raw_once(&listener, b"HTTP/1.1 200 OK\r\ncontent-length: 100\r\n\r\n");
            // Attempt 3: 404 miss succeeds.
            serve_once(&listener, "HTTP/1.1 404 Not Found", b"");
        });

        let start = Instant::now();
        let fetched = RemoteClients::with_retry(FAST_RETRY)
            .endpoint(&remote_config)
            .unwrap()
            .fetch(&key(), &both(), &CancellationToken::new())
            .await
            .unwrap();
        assert_eq!(fetched, []);
        assert!(start.elapsed() < Duration::from_secs(5), "503 Retry-After: 60 should be ignored");
        server.join().unwrap();
    }

    #[tokio::test]
    async fn download_retries_header_and_mid_stream_network_errors() {
        let dir = tempfile::tempdir().unwrap();
        let cache_dir = AbsolutePathBuf::new(dir.path().to_path_buf()).unwrap();
        let archive_bytes = build_valid_archive();

        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let remote_config =
            anonymous(&vt_str::format!("http://{}/projects/test", listener.local_addr().unwrap()));
        let server = std::thread::spawn(move || {
            let truncated_prefix = &archive_bytes[..archive_bytes.len() / 2];
            // Attempt 1: 503 before headers.
            serve_once(&listener, "HTTP/1.1 503 Service Unavailable", b"busy");
            // Attempt 2: valid prefix truncated before announced Content-Length -> mid-stream network error.
            serve_raw_once(
                &listener,
                &[
                    vt_str::format!(
                        "HTTP/1.1 200 OK\r\nconnection: close\r\ncontent-length: {}\r\n\r\n",
                        archive_bytes.len()
                    )
                    .as_bytes(),
                    truncated_prefix,
                ]
                .concat(),
            );
            // Attempt 3: complete valid archive.
            serve_raw_once(
                &listener,
                &[
                    vt_str::format!(
                        "HTTP/1.1 200 OK\r\nconnection: close\r\ncontent-length: {}\r\n\r\n",
                        archive_bytes.len()
                    )
                    .as_bytes(),
                    &archive_bytes,
                ]
                .concat(),
            );
        });

        RemoteClients::with_retry(FAST_RETRY)
            .endpoint(&remote_config)
            .unwrap()
            .download_archive(
                "1",
                &[RelativePathBuf::new("dist/out.txt").unwrap()].into(),
                &archive_path(&cache_dir),
                &CancellationToken::new(),
            )
            .await
            .unwrap();
        assert!(archive_path(&cache_dir).as_path().is_file());
        assert_eq!(archive_files(&cache_dir), 1);
        server.join().unwrap();
    }

    #[tokio::test]
    async fn store_retries_transient_errors_and_resends_blob() {
        let dir = tempfile::tempdir().unwrap();
        let cache_dir = AbsolutePathBuf::new(dir.path().to_path_buf()).unwrap();
        std::fs::write(cache_dir.join("uploader.tar.zst").as_path(), b"archive bytes").unwrap();

        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let remote_config =
            anonymous(&vt_str::format!("http://{}/projects/test", listener.local_addr().unwrap()));
        let server = std::thread::spawn(move || {
            let first = serve_raw_once(
                &listener,
                b"HTTP/1.1 503 Service Unavailable\r\nretry-after: 60\r\nconnection: close\r\ncontent-length: 0\r\n\r\n",
            );
            // Drop connection before sending headers on attempt 2.
            {
                let (stream, _) = listener.accept().unwrap();
                drop(stream);
            }
            let third = serve_once(&listener, "HTTP/1.1 200 OK", b"");
            (first, third)
        });

        RemoteClients::with_retry(FAST_RETRY)
            .endpoint(&remote_config)
            .unwrap()
            .store(&key(), b"value", StoreBlob::File(&cache_dir.join("uploader.tar.zst")))
            .await
            .unwrap();
        let (first, third) = server.join().unwrap();
        let blob_part =
            b"name=\"blob\"\r\nContent-Type: application/octet-stream\r\n\r\narchive bytes\r\n";
        assert!(contains(&first, blob_part));
        assert!(contains(&third, blob_part));
    }

    /// A 400 that states no protocol version may be a version 1 server
    /// refusing the request's shape, so the request goes out once more in
    /// version 1's. That isn't a retry: the same answer to it fails the
    /// request.
    #[tokio::test]
    async fn non_retryable_statuses_fail_without_retrying() {
        for (status_line, requests) in [
            ("HTTP/1.1 400 Bad Request", 2),
            ("HTTP/1.1 401 Unauthorized", 1),
            ("HTTP/1.1 403 Forbidden", 1),
            ("HTTP/1.1 413 Payload Too Large", 1),
            ("HTTP/1.1 501 Not Implemented", 1),
        ] {
            let listener = TcpListener::bind("127.0.0.1:0").unwrap();
            let remote_config = anonymous(&vt_str::format!(
                "http://{}/projects/test",
                listener.local_addr().unwrap()
            ));
            let server = {
                let listener = listener.try_clone().unwrap();
                std::thread::spawn(move || {
                    for _ in 0..requests {
                        serve_once(&listener, status_line, b"nope");
                    }
                })
            };

            let clients = RemoteClients::with_retry(FAST_RETRY);
            let error = store_record(&clients, &remote_config).await.unwrap_err();
            assert!(matches!(error, UploadError::Remote(_)), "{status_line}: {error:?}");
            server.join().unwrap();
            assert!(no_request_waiting(&listener), "{status_line} should not retry");
        }
    }

    #[tokio::test]
    async fn rate_limit_429_respects_retry_after() {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let remote_config =
            anonymous(&vt_str::format!("http://{}/projects/test", listener.local_addr().unwrap()));
        let cooldown = Duration::from_millis(80);
        let retry = RetryConfig {
            read: RetryPolicy { max_retry_after: cooldown, ..FAST_RETRY.read },
            store: RetryPolicy { max_retry_after: cooldown, ..FAST_RETRY.store },
            ..FAST_RETRY
        };
        let server = std::thread::spawn(move || {
            // `Retry-After: 5` is clamped to `cooldown` (80 ms).
            serve_raw_once(
                &listener,
                b"HTTP/1.1 429 Too Many Requests\r\nretry-after: 5\r\nconnection: close\r\ncontent-length: 0\r\n\r\n",
            );
            serve_once(&listener, "HTTP/1.1 200 OK", b"");
        });

        let clients = RemoteClients::with_retry(retry);
        let start = Instant::now();
        store_record(&clients, &remote_config).await.unwrap();
        assert!(
            start.elapsed() >= Duration::from_millis(60),
            "429 Retry-After cooldown was not respected: {:?}",
            start.elapsed()
        );
        server.join().unwrap();
    }

    #[tokio::test]
    async fn rate_limit_429_pauses_same_kind_peers_without_stalling_reads() {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let remote_config =
            anonymous(&vt_str::format!("http://{}/projects/test", listener.local_addr().unwrap()));
        let cooldown = Duration::from_millis(200);
        let retry = RetryConfig {
            read: RetryPolicy { max_retries: 0, max_retry_after: cooldown, ..FAST_RETRY.read },
            store: RetryPolicy { max_retries: 0, max_retry_after: cooldown, ..FAST_RETRY.store },
            ..FAST_RETRY
        };
        let server = std::thread::spawn(move || {
            serve_raw_once(
                &listener,
                b"HTTP/1.1 429 Too Many Requests\r\nretry-after: 5\r\nconnection: close\r\ncontent-length: 0\r\n\r\n",
            );
            serve_once(&listener, "HTTP/1.1 404 Not Found", b"");
            serve_once(&listener, "HTTP/1.1 200 OK", b"");
        });

        let clients = RemoteClients::with_retry(retry);
        let rate_limited_at = Instant::now();
        let err = store_record(&clients, &remote_config).await.unwrap_err();
        assert!(
            matches!(err, UploadError::Remote(ref r) if matches!(r.retry_hint(), RetryHint::RateLimited { .. })),
            "{err:?}"
        );

        let endpoint = clients.endpoint(&remote_config).unwrap();
        assert_eq!(endpoint.fetch(&key(), &both(), &CancellationToken::new()).await.unwrap(), []);
        // Fetch must complete well before the store's 200 ms cooldown elapses.
        assert!(
            rate_limited_at.elapsed() < Duration::from_millis(150),
            "store 429 should not stall fetch: {:?}",
            rate_limited_at.elapsed()
        );

        // Peer store must wait until the full 200 ms cooldown measured from the 429.
        store_record(&clients, &remote_config).await.unwrap();
        assert!(
            rate_limited_at.elapsed() >= Duration::from_millis(180),
            "peer store did not wait for shared 429 cooldown: {:?}",
            rate_limited_at.elapsed()
        );
        server.join().unwrap();
    }

    #[tokio::test]
    async fn outage_breaker_short_circuits_per_kind_independently() {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let remote_config =
            anonymous(&vt_str::format!("http://{}/projects/test", listener.local_addr().unwrap()));
        let retry = RetryConfig {
            outage_threshold: 2,
            outage_cooldown: Duration::from_secs(30),
            ..NO_RETRY
        };
        let server = {
            let listener = listener.try_clone().unwrap();
            std::thread::spawn(move || {
                // Store #1 fails, interleaved fetch succeeds (must not reset store failures),
                // store #2 fails (opens store breaker), fetch still works,
                // then two fetch failures open read breaker.
                serve_once(&listener, "HTTP/1.1 503 Service Unavailable", b"down");
                serve_once(&listener, "HTTP/1.1 404 Not Found", b"");
                serve_once(&listener, "HTTP/1.1 503 Service Unavailable", b"down");
                serve_once(&listener, "HTTP/1.1 404 Not Found", b"");
                serve_once(&listener, "HTTP/1.1 503 Service Unavailable", b"down");
                serve_once(&listener, "HTTP/1.1 503 Service Unavailable", b"down");
            })
        };

        let clients = RemoteClients::with_retry(retry);
        let endpoint = clients.endpoint(&remote_config).unwrap();
        let fetch = || async { endpoint.fetch(&key(), &both(), &CancellationToken::new()).await };

        let err = store_record(&clients, &remote_config).await.unwrap_err();
        assert!(
            matches!(err, UploadError::Remote(ref r) if r.retry_hint() == RetryHint::Outage),
            "{err:?}"
        );
        // A successful fetch must not reset consecutive store failures.
        assert_eq!(fetch().await.unwrap(), []);
        let err = store_record(&clients, &remote_config).await.unwrap_err();
        assert!(
            matches!(err, UploadError::Remote(ref r) if r.retry_hint() == RetryHint::Outage),
            "{err:?}"
        );

        // Store breaker is now open, but reads still reach the server.
        assert_eq!(fetch().await.unwrap(), []);
        let err = store_record(&clients, &remote_config).await.unwrap_err();
        assert!(matches!(err, UploadError::Unavailable), "{err:?}");
        assert_eq!(err.to_string(), "remote cache temporarily unavailable");

        // Two consecutive fetch failures open the read breaker as well.
        for _ in 0..2 {
            let err = fetch().await.unwrap_err();
            assert!(
                matches!(err, ReadError::Fetch(ref r) if r.retry_hint() == RetryHint::Outage),
                "{err:?}"
            );
        }
        server.join().unwrap();

        let err = fetch().await.unwrap_err();
        assert!(matches!(err, ReadError::Unavailable), "{err:?}");
        assert_eq!(err.to_string(), "remote cache temporarily unavailable");
        assert!(no_request_waiting(&listener));
    }

    #[tokio::test]
    async fn concurrent_stores_are_capped_at_max_concurrent_stores() {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let remote_config =
            anonymous(&vt_str::format!("http://{}/projects/test", listener.local_addr().unwrap()));
        let total_stores = MAX_CONCURRENT_STORES * 2;
        let in_flight = Arc::new(AtomicUsize::new(0));
        let max_in_flight = Arc::new(AtomicUsize::new(0));
        let (release_tx, release_rx) = std::sync::mpsc::channel::<()>();
        let release_rx = Arc::new(Mutex::new(release_rx));
        let (filled_tx, filled_rx) = std::sync::mpsc::channel::<()>();

        let server = {
            let in_flight = Arc::clone(&in_flight);
            let max_in_flight = Arc::clone(&max_in_flight);
            std::thread::spawn(move || {
                let mut handlers = Vec::with_capacity(total_stores);
                for _ in 0..total_stores {
                    let (mut stream, _) = listener.accept().unwrap();
                    let in_flight = Arc::clone(&in_flight);
                    let max_in_flight = Arc::clone(&max_in_flight);
                    let release_rx = Arc::clone(&release_rx);
                    let filled_tx = filled_tx.clone();
                    handlers.push(std::thread::spawn(move || {
                        let mut request = Vec::new();
                        let mut buf = [0; 4096];
                        let header_end = loop {
                            let n = stream.read(&mut buf).unwrap();
                            assert_ne!(n, 0);
                            request.extend_from_slice(&buf[..n]);
                            if let Some(pos) =
                                request.windows(4).position(|window| window == b"\r\n\r\n")
                            {
                                break pos + 4;
                            }
                        };
                        let content_length: usize = std::str::from_utf8(&request[..header_end])
                            .unwrap()
                            .lines()
                            .find_map(|line| {
                                let (name, value) = line.split_once(':')?;
                                name.eq_ignore_ascii_case("content-length")
                                    .then(|| value.trim().parse().unwrap())
                            })
                            .unwrap_or(0);
                        while request.len() < header_end + content_length {
                            let n = stream.read(&mut buf).unwrap();
                            assert_ne!(n, 0);
                            request.extend_from_slice(&buf[..n]);
                        }
                        let current = in_flight.fetch_add(1, Ordering::SeqCst) + 1;
                        max_in_flight.fetch_max(current, Ordering::SeqCst);
                        if current == MAX_CONCURRENT_STORES {
                            let _ = filled_tx.send(());
                        }
                        let _ = release_rx.lock().unwrap().recv();
                        in_flight.fetch_sub(1, Ordering::SeqCst);
                        stream
                            .write_all(b"HTTP/1.1 200 OK\r\nconnection: close\r\ncontent-length: 0\r\n\r\n")
                            .unwrap();
                    }));
                }
                for handler in handlers {
                    handler.join().unwrap();
                }
            })
        };

        let clients = RemoteClients::with_retry(FAST_RETRY);
        let mut tasks = Vec::with_capacity(total_stores);
        for _ in 0..total_stores {
            tasks.push(tokio::spawn(store_record(&clients, &remote_config)));
        }

        tokio::task::spawn_blocking(move || {
            filled_rx.recv().unwrap();
            for _ in 0..total_stores {
                release_tx.send(()).unwrap();
            }
        })
        .await
        .unwrap();

        for task in tasks {
            task.await.unwrap().unwrap();
        }
        server.join().unwrap();
        assert_eq!(max_in_flight.load(Ordering::SeqCst), MAX_CONCURRENT_STORES);
    }

    #[tokio::test]
    async fn interrupting_the_wait_cancels_the_uploads() {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let remote_config =
            anonymous(&vt_str::format!("http://{}/projects/test", listener.local_addr().unwrap()));
        let total = MAX_CONCURRENT_STORES + 2;
        let (all_slots_filled_tx, all_slots_filled_rx) = oneshot::channel();
        std::thread::spawn(move || {
            // Hold open `MAX_CONCURRENT_STORES` requests while more uploads are
            // pending so cancelling interrupts both active and queued uploads.
            let mut streams = Vec::new();
            for _ in 0..MAX_CONCURRENT_STORES {
                let Ok((mut stream, _)) = listener.accept() else { break };
                let mut request = Vec::new();
                let mut buf = [0; 1024];
                while !request.windows(4).any(|window| window == b"\r\n\r\n") {
                    match stream.read(&mut buf) {
                        Ok(0) | Err(_) => break,
                        Ok(n) => request.extend_from_slice(&buf[..n]),
                    }
                }
                streams.push(stream);
            }
            let _ = all_slots_filled_tx.send(());
            // Wait until the client drops the connections on cancel.
            for mut stream in streams {
                let mut buf = [0; 64];
                while stream.read(&mut buf).is_ok_and(|n| n > 0) {}
            }
        });

        let clients = RemoteClients::default();
        let uploads = RemoteUploads::default();
        let mut errors = Vec::with_capacity(total);
        for _ in 0..total {
            let error = Arc::new(OnceLock::new());
            uploads.spawn(store_record(&clients, &remote_config), Arc::clone(&error));
            errors.push(error);
        }
        all_slots_filled_rx.await.unwrap();
        assert_eq!(uploads.pending(), total);

        let interrupt_token = CancellationToken::new();
        tokio::join!(uploads.wait(&interrupt_token), async { interrupt_token.cancel() });
        assert_eq!(uploads.pending(), 0);
        for error in errors {
            assert!(matches!(error.get(), Some(UploadError::Interrupted)), "{error:?}");
        }
    }

    #[test]
    fn blocked_header_names_match_vt_graph() {
        assert_eq!(
            vt_graph::config::remote_cache::BLOCKED_HEADER_NAMES,
            vt_remote_cache::BLOCKED_HEADER_NAMES,
        );
    }

    #[test]
    fn different_headers_use_separate_clients() {
        use std::collections::BTreeMap;

        use vt_plan::remote_cache::Secret;

        let clients = RemoteClients::with_retry(NO_RETRY);
        let url = "http://127.0.0.1:1/projects/test";
        let make = |val: &str| ResolvedRemoteCacheConfig {
            headers: RemoteCacheHeaders::new(BTreeMap::from([(
                HeaderName::parse("X-Tenant").unwrap(),
                Secret::new(Arc::from(val)),
            )])),
            ..anonymous(url)
        };

        let endpoint_a = clients.endpoint(&make("alpha")).unwrap();
        let endpoint_a_again = clients.endpoint(&make("alpha")).unwrap();
        let endpoint_b = clients.endpoint(&make("beta")).unwrap();
        assert!(Arc::ptr_eq(&endpoint_a, &endpoint_a_again));
        assert!(!Arc::ptr_eq(&endpoint_a, &endpoint_b));
    }

    #[test]
    fn resolves_tls_settings_when_the_first_client_is_created() {
        let calls = Arc::new(AtomicUsize::new(0));
        let clients = RemoteClients::new(true, {
            let calls = Arc::clone(&calls);
            move || {
                calls.fetch_add(1, Ordering::Relaxed);
                TlsConfig::default()
            }
        });
        assert_eq!(calls.load(Ordering::Relaxed), 0);

        clients.endpoint(&anonymous("http://127.0.0.1:1/a")).unwrap();
        assert_eq!(calls.load(Ordering::Relaxed), 1);
        clients.endpoint(&anonymous("http://127.0.0.1:1/b")).unwrap();
        assert_eq!(calls.load(Ordering::Relaxed), 1);
    }

    #[test]
    fn build_headers_accepts_empty_and_rejects_unchecked_invalid_secret() {
        use std::collections::BTreeMap;

        use vt_plan::remote_cache::Secret;

        let empty_headers = RemoteCacheHeaders::new(BTreeMap::from([(
            HeaderName::parse("X-Empty").unwrap(),
            Secret::new(Arc::from("")),
        )]));
        let built = build_headers(&empty_headers).unwrap();
        let value = built.get("x-empty").unwrap();
        assert_eq!(value.as_bytes(), b"");
        assert!(value.is_sensitive());

        let headers = RemoteCacheHeaders::new(BTreeMap::from([(
            HeaderName::parse("X-Api-Key").unwrap(),
            Secret::new(Arc::from("bad\r\nvalue")),
        )]));
        let err = build_headers(&headers).unwrap_err();
        assert!(
            matches!(err, vt_remote_cache::Error::InvalidHeaderValue(ref h) if h == "x-api-key")
        );
        assert_eq!(err.to_string(), "invalid value for remote cache header 'x-api-key'");
        assert_eq!(err.retry_hint(), vt_remote_cache::RetryHint::Local);
    }
}
