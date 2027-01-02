//! The remote cache tier. After a local miss, the task's entries are fetched
//! from the remote cache, and after a local update in `read-write` mode, the
//! entry is uploaded to it. Entries are opaque bytes to the remote cache:
//!
//! | Field   | Contents                                                      |
//! | ------- | ------------------------------------------------------------- |
//! | key     | The cache schema version, the task's local key, then a branch |
//! | value   | The [`CacheEntry`], as in the local cache                     |
//! | blob    | The `.tar.zst` output archive, named by a hash of its bytes   |
//!
//! The server keeps only a few entries per key. With the branch in the key,
//! branches don't push out each other's entries, and builds of the default
//! branch don't restore what a pull request built, maybe with other tools:
//!
//! | Run on             | Reads the entries of, in this order     | Stores under       |
//! | ------------------ | --------------------------------------- | ------------------ |
//! | the default branch | the default branch                      | the default branch |
//! | another branch     | it, the default branch                  | it                 |
//! | a pull request     | its head, its base, the default branch  | its head           |
//! | no branch          | the default branch                      | nothing            |
//!
//! [`ResolvedRemoteCacheConfig`] has the branches of a run. Runs that may build
//! something else than their branch, such as most events on GitHub Actions,
//! store nothing.

mod retry;

use std::{
    fs::File,
    io::{self, Read as _, Write as _},
    sync::{Arc, LazyLock, Mutex, OnceLock, PoisonError},
    time::{Duration, Instant},
};

use rustc_hash::FxHashMap;
use sha2::{Digest as _, Sha256};
use tokio::sync::Semaphore;
use tokio_util::{sync::CancellationToken, task::TaskTracker};
use tracing::Instrument as _;
use vt_path::{AbsolutePath, AbsolutePathBuf};
use vt_plan::remote_cache::{
    HeaderName, NoUploadBranch, RemoteCacheAuth, RemoteCacheHeaders, ResolvedRemoteCacheConfig,
};
use vt_remote_cache::{
    Client, Entry, HeaderMap, HeaderName as HttpHeaderName, HeaderValue, RetryHint, TlsConfig,
    auth::{Anonymous, Auth, GithubOidc},
};
use vt_str::Str;

use self::retry::{OperationError, Operations, RetryPolicy};
use super::{
    CACHE_SCHEMA_VERSION, CacheEntry, CacheHit, CacheHitSource, CacheMiss, FileCheck, archive,
    entries::{DecodeValueError, decode_value},
    validation::{EntryMiss, MissReason, Validation},
};

/// If set, failed remote cache requests are retried without a delay. Internal:
/// tests set this so that retries don't take time.
pub const NO_BACKOFF_ENV: &str = "VP_RUN_INTERNAL_REMOTE_CACHE_NO_BACKOFF";

/// Maximum number of concurrent remote cache uploads in flight per endpoint.
///
/// Bounding uploads per endpoint shapes bursts against backends with
/// per-isolate admission limits, prevents uplink thrashing, and caps open
/// archive file handles.
const MAX_CONCURRENT_STORES: usize = 4;

/// The largest value the server takes. Larger entries stay local.
const MAX_VALUE_SIZE: usize = 4 * 1024 * 1024;

/// The largest blob the server takes. Entries with larger archives stay local,
/// and a download is stopped past it.
const MAX_BLOB_SIZE: u64 = 64 * 1024 * 1024;

/// Why an entry wasn't uploaded.
#[derive(Debug, thiserror::Error)]
pub enum UploadError {
    #[error(transparent)]
    Remote(#[from] vt_remote_cache::Error),
    #[error(transparent)]
    NoBranch(#[from] NoUploadBranch),
    #[error("cache entry is larger than {} MiB", MAX_VALUE_SIZE >> 20)]
    ValueTooLarge,
    #[error("output archive is larger than {} MiB", MAX_BLOB_SIZE >> 20)]
    ArchiveTooLarge,
    /// Ctrl-C cancelled the upload before it finished.
    #[error("interrupted")]
    Interrupted,
    /// Another upload to this endpoint failed a moment ago, so this one was
    /// skipped (see [`Operations::run`]).
    #[error("remote cache temporarily unavailable")]
    Unavailable,
}

impl OperationError for UploadError {
    fn retry_hint(&self) -> RetryHint {
        match self {
            Self::Remote(err) => err.retry_hint(),
            Self::NoBranch(_)
            | Self::ValueTooLarge
            | Self::ArchiveTooLarge
            | Self::Interrupted
            | Self::Unavailable => RetryHint::GiveUp,
        }
    }

    fn unavailable() -> Self {
        Self::Unavailable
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
    /// The value has an output archive but the entry has no blob, or the
    /// other way around.
    #[error("remote cache entry's blob doesn't match its value")]
    MismatchedBlob,
    /// The downloaded bytes don't have the hash that the blob's name states.
    #[error("downloaded archive is corrupt")]
    CorruptArchive,
    #[error("downloaded archive is larger than {} MiB", MAX_BLOB_SIZE >> 20)]
    ArchiveTooLarge,
    #[error("failed to write the downloaded archive")]
    WriteArchive(#[source] io::Error),
    /// The run was cancelled, by Ctrl-C or fast-fail, before the read
    /// finished. The task doesn't start then, so this miss isn't reported.
    #[error("cancelled")]
    Cancelled,
    /// Another read from this endpoint failed a moment ago, so this one was
    /// skipped (see [`Operations::run`]).
    #[error("remote cache temporarily unavailable")]
    Unavailable,
}

impl OperationError for ReadError {
    fn retry_hint(&self) -> RetryHint {
        match self {
            Self::Fetch(err) | Self::Download(err) => err.retry_hint(),
            Self::CorruptValue(_)
            | Self::MismatchedBlob
            | Self::CorruptArchive
            | Self::ArchiveTooLarge
            | Self::WriteArchive(_)
            | Self::Cancelled
            | Self::Unavailable => RetryHint::GiveUp,
        }
    }

    fn unavailable() -> Self {
        Self::Unavailable
    }
}

impl ReadError {
    pub(super) fn into_miss(self) -> CacheMiss {
        CacheMiss::RemoteReadFailed(Arc::new(self))
    }
}

/// The key in the remote cache for the entries that runs of `branch` stored for
/// the task with the local key `task_key`. Clients that encode entries
/// differently share an endpoint, so it starts with the schema version, which
/// the local cache has in its folder's name. Only the branch, at the end, varies
/// in length.
fn remote_key(task_key: &[u8; 32], branch: &str) -> Vec<u8> {
    [CACHE_SCHEMA_VERSION.to_be_bytes().as_slice(), task_key, branch.as_bytes()].concat()
}

/// Look for a hit in the fetched `entries`, and return it with the name of the
/// blob to download. The entries are checked with `validation` in their order,
/// and the first valid one is the hit. One that doesn't decode, or whose blob
/// doesn't match its value, is a read failure.
pub(super) fn resolve(
    entries: Vec<Entry>,
    validation: &Validation,
) -> Result<(CacheHit, Option<Str>), CacheMiss> {
    let mut reason = MissReason::default();
    for (index, entry) in entries.into_iter().enumerate() {
        let start = Instant::now();
        let value_bytes = entry.value.len();
        let checked = check_entry(entry, validation, reason.file_check(validation));
        tracing::debug!(
            index,
            value_bytes,
            valid = checked.is_ok(),
            elapsed = ?start.elapsed(),
            "checked a remote cache entry"
        );
        match checked {
            Ok(hit) => return Ok(hit),
            Err(miss) => reason.add(miss),
        }
    }
    Err(reason.into_miss())
}

/// Check one entry, as [`resolve`] describes.
fn check_entry(
    Entry { value, blob }: Entry,
    validation: &Validation,
    file_check: FileCheck,
) -> Result<(CacheHit, Option<Str>), EntryMiss> {
    let failed = |err: ReadError| EntryMiss::Invalid(err.into_miss());
    let entry: CacheEntry =
        decode_value(&value).map_err(|err| failed(ReadError::CorruptValue(err)))?;
    if entry.value.outputs.is_some() != blob.is_some() {
        return Err(failed(ReadError::MismatchedBlob));
    }
    validation.check(&entry, file_check)?;
    let baseline = Validation::describe(&entry, validation.file_check);
    let hit = CacheHit {
        entry: Box::new(entry),
        archive: None,
        source: CacheHitSource::Remote,
        baseline,
    };
    Ok((hit, blob))
}

/// An endpoint, its auth, and its custom headers. Each has its own client.
#[derive(Debug, PartialEq, Eq, Hash)]
struct ClientKey {
    url: Arc<str>,
    auth: RemoteCacheAuth,
    headers: Arc<[(HeaderName, vt_plan::remote_cache::Secret)]>,
}

/// An endpoint's client, and what its operations share.
#[derive(Debug)]
struct RemoteEndpoint {
    client: Client,
    /// Bounds concurrent uploads in flight for this endpoint.
    store_permits: Semaphore,
    /// Fetches and downloads. Their pauses are separate from those of uploads,
    /// so that uploads that fail don't keep tasks from reading.
    reads: Operations,
    uploads: Operations,
}

impl RemoteEndpoint {
    fn new(
        remote_config: &ResolvedRemoteCacheConfig,
        no_backoff: bool,
        tls: &TlsConfig,
    ) -> Result<Self, vt_remote_cache::Error> {
        let headers = build_headers(&remote_config.headers)?;
        let client =
            Client::new(&remote_config.url, build_auth(&remote_config.auth), headers, tls)?;
        let operations = |policy: RetryPolicy| {
            let base_delay = if no_backoff { Duration::ZERO } else { policy.base_delay };
            Operations::new(RetryPolicy { base_delay, ..policy })
        };
        Ok(Self {
            client,
            store_permits: Semaphore::new(MAX_CONCURRENT_STORES),
            reads: operations(RetryPolicy::READ),
            uploads: operations(RetryPolicy::UPLOAD),
        })
    }

    /// Upload the output archive at `archive`, if there is one, then store
    /// `value` under `key` with it.
    async fn store(
        &self,
        key: &[u8],
        value: &[u8],
        archive: Option<AbsolutePathBuf>,
    ) -> Result<(), UploadError> {
        let queue_start = Instant::now();
        let _permit = self.store_permits.acquire().await.expect("store semaphore is never closed");
        let queued = queue_start.elapsed();
        if !queued.is_zero() {
            tracing::debug!(?queued, "acquired remote cache upload slot");
        }
        let blob = match archive {
            Some(path) => {
                let hashed = tokio::task::spawn_blocking(move || {
                    let name = hash_file(&path).map_err(vt_remote_cache::Error::ReadBlob)?;
                    Ok::<_, UploadError>((name, path))
                });
                Some(hashed.await.expect("hashing a file doesn't panic")?)
            }
            None => None,
        };
        self.uploads
            .run("upload", || async {
                if let Some((name, path)) = &blob {
                    self.client.upload(name, path).await?;
                }
                let name = blob.as_ref().map(|(name, _)| name.as_str());
                Ok(self.client.store(key, value, name).await?)
            })
            .await
    }
}

/// The name of a blob whose bytes were hashed with `hasher`.
fn blob_name(hasher: Sha256) -> Str {
    let mut name = Str::from("sha256-");
    for byte in hasher.finalize() {
        name.push_str(&vt_str::format!("{byte:02x}"));
    }
    name
}

/// The name of the blob with the contents of the file at `path`.
fn hash_file(path: &AbsolutePath) -> io::Result<Str> {
    let mut hasher = Sha256::new();
    let mut file = File::open(path.as_path())?;
    let mut buf = vec![0; 64 * 1024];
    loop {
        let len = file.read(&mut buf)?;
        if len == 0 {
            return Ok(blob_name(hasher));
        }
        hasher.update(&buf[..len]);
    }
}

/// Remote cache clients, each created when its endpoint is first used with
/// its auth.
#[derive(Debug)]
pub struct RemoteClients {
    clients: Mutex<FxHashMap<ClientKey, Arc<RemoteEndpoint>>>,
    /// Retry without a delay.
    no_backoff: bool,
    /// Resolved when the first client is created.
    tls: LazyLock<TlsConfig, Box<dyn FnOnce() -> TlsConfig + Send>>,
}

impl Default for RemoteClients {
    fn default() -> Self {
        Self::new(false, TlsConfig::default)
    }
}

impl RemoteClients {
    /// Clients that retry without a delay if `no_backoff` is set. `tls` is
    /// called once, when the first client is created.
    pub(super) fn new(no_backoff: bool, tls: impl FnOnce() -> TlsConfig + Send + 'static) -> Self {
        Self {
            clients: Mutex::new(FxHashMap::default()),
            no_backoff,
            tls: LazyLock::new(Box::new(tls)),
        }
    }

    fn endpoint(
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
        let endpoint = Arc::new(RemoteEndpoint::new(remote_config, self.no_backoff, tls)?);
        clients.insert(key, Arc::clone(&endpoint));
        drop(clients);
        Ok(endpoint)
    }

    /// Fetch the entries of the task with the local key `task_key` from the
    /// remote cache that `remote_config` configures: those of each branch that
    /// the run reads, in that order, and newest first within a branch. Stops when
    /// `cancel_token` is cancelled.
    pub(super) async fn fetch(
        &self,
        remote_config: &ResolvedRemoteCacheConfig,
        task_key: &[u8; 32],
        cancel_token: &CancellationToken,
    ) -> Result<Vec<Entry>, ReadError> {
        let endpoint = self.endpoint(remote_config).map_err(ReadError::Fetch)?;
        let branches = remote_config.branches.iter();
        let keys: Vec<_> = branches.map(|branch| remote_key(task_key, branch)).collect();
        let fetch = endpoint.reads.run("fetch", || async {
            endpoint.client.fetch(&keys).await.map_err(ReadError::Fetch)
        });
        cancel_token.run_until_cancelled(fetch).await.unwrap_or(Err(ReadError::Cancelled))
    }

    /// Download the blob `blob` from the remote cache that `remote_config`
    /// configures into `cache_dir`, checking that it has the hash in its name.
    /// If that fails, or `cancel_token` is cancelled, the file is removed.
    /// Returns the archive's file name.
    pub(super) async fn download_archive(
        &self,
        remote_config: &ResolvedRemoteCacheConfig,
        blob: &str,
        cache_dir: &AbsolutePath,
        cancel_token: &CancellationToken,
    ) -> Result<Str, ReadError> {
        let start = Instant::now();
        let endpoint = self.endpoint(remote_config).map_err(ReadError::Download)?;
        let archive_name = vt_str::format!("{}.tar.zst", uuid::Uuid::new_v4());
        let archive_path = cache_dir.join(archive_name.as_str());
        let download = endpoint
            .reads
            .run("download", async || download_once(&endpoint.client, blob, &archive_path).await);
        let result =
            cancel_token.run_until_cancelled(download).await.unwrap_or(Err(ReadError::Cancelled));
        if result.is_err() {
            // Best-effort cleanup: the file may not have been created.
            let _ = std::fs::remove_file(archive_path.as_path());
        }
        tracing::debug!(
            ok = result.is_ok(),
            bytes = result.as_ref().ok().and_then(|&()| archive::file_size(&archive_path)),
            elapsed = ?start.elapsed(),
            "downloaded an output archive"
        );
        result.map(|()| archive_name)
    }

    /// Prepare to upload an entry that was just recorded locally to the remote
    /// cache that `remote_config` configures: `value`, its encoded bytes, with the
    /// output archive at `archive`, for the task with the local key `task_key`,
    /// under `branch`. Nothing is sent until the returned future is polled, so a
    /// run without a branch, an invalid endpoint or an entry that is too large
    /// fails here. The future owns everything the upload needs, so it can run in
    /// a spawned task.
    pub(super) fn prepare_upload(
        &self,
        remote_config: &ResolvedRemoteCacheConfig,
        branch: &Result<Str, NoUploadBranch>,
        task_key: &[u8; 32],
        value: Vec<u8>,
        archive: Option<AbsolutePathBuf>,
    ) -> Result<impl Future<Output = Result<(), UploadError>> + Send + use<>, UploadError> {
        let key = remote_key(task_key, branch.as_ref().map_err(|reason| *reason)?);
        let endpoint = self.endpoint(remote_config)?;
        if value.len() > MAX_VALUE_SIZE {
            return Err(UploadError::ValueTooLarge);
        }
        let archive_bytes = archive.as_deref().and_then(archive::file_size);
        if archive_bytes.is_some_and(|size| size > MAX_BLOB_SIZE) {
            return Err(UploadError::ArchiveTooLarge);
        }
        tracing::debug!(value_bytes = value.len(), archive_bytes, "prepared a remote cache upload");
        Ok(async move { endpoint.store(&key, &value, archive).await })
    }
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

/// Single attempt to download the blob `name` to `path`, checking its hash.
async fn download_once(client: &Client, name: &str, path: &AbsolutePath) -> Result<(), ReadError> {
    let mut download = client.download(name).await.map_err(ReadError::Download)?;
    let mut file = File::create(path.as_path()).map_err(ReadError::WriteArchive)?;
    let mut hasher = Sha256::new();
    let mut size = 0;
    while let Some(chunk) = download.chunk().await.map_err(ReadError::Download)? {
        size += chunk.len() as u64;
        if size > MAX_BLOB_SIZE {
            return Err(ReadError::ArchiveTooLarge);
        }
        file.write_all(&chunk).map_err(ReadError::WriteArchive)?;
        hasher.update(&chunk);
    }
    if blob_name(hasher) != name {
        return Err(ReadError::CorruptArchive);
    }
    Ok(())
}

#[cfg(test)]
pub(in crate::session) mod tests {
    use std::{
        collections::BTreeMap,
        net::TcpListener,
        sync::atomic::{AtomicUsize, Ordering},
    };

    use tokio::sync::oneshot;
    use vt_graph::config::ResolvedGlobConfig;
    use vt_path::RelativePathBuf;
    use vt_plan::{
        cache_metadata::{EnvValueHash, SpawnFingerprint},
        remote_cache::{GithubOidcAuth, Secret},
    };
    use wincode::SchemaWrite;

    use super::*;
    use crate::session::cache::{
        CacheEntryValue, Change, ExecutionConfig, InputChangeKind, deserialize_cache,
        entries::{encode_value, tests::cache_value},
        serialize_cache,
        validation::tests::validation,
    };

    /// Clients that retry without a delay.
    fn clients() -> RemoteClients {
        RemoteClients::new(true, TlsConfig::default)
    }

    /// A config whose spawn fingerprint runs `vtt build`. `SpawnFingerprint`'s
    /// fields are private to `vt_plan`, so it's decoded from types with the
    /// same encoding. Update them if `SpawnFingerprint` changes.
    pub fn execution_config(input_config: ResolvedGlobConfig) -> ExecutionConfig {
        #[derive(SchemaWrite)]
        enum ProgramFingerprintLayout {
            OutsideWorkspace { program_name: Str },
        }
        #[derive(SchemaWrite)]
        struct SpawnFingerprintLayout {
            cwd: RelativePathBuf,
            program_fingerprint: ProgramFingerprintLayout,
            args: Arc<[Str]>,
            fingerprinted_envs: BTreeMap<Str, EnvValueHash>,
            untracked_env_config: Arc<[Str]>,
        }

        let layout = SpawnFingerprintLayout {
            cwd: RelativePathBuf::default(),
            program_fingerprint: ProgramFingerprintLayout::OutsideWorkspace {
                program_name: Str::from("vtt"),
            },
            args: Arc::from([Str::from("build")]),
            fingerprinted_envs: BTreeMap::new(),
            untracked_env_config: Arc::from([]),
        };
        let spawn_fingerprint: SpawnFingerprint =
            deserialize_cache(&serialize_cache(&layout).unwrap()).unwrap();
        ExecutionConfig {
            spawn_fingerprint,
            input_config,
            output_config: ResolvedGlobConfig::default_auto(),
        }
    }

    /// A cached run with `value` and the default config.
    fn cache_entry(value: CacheEntryValue) -> CacheEntry {
        CacheEntry { config: execution_config(ResolvedGlobConfig::default_auto()), value }
    }

    /// A remote entry with `value`, encoded as uploads encode it, and the blob
    /// `blob`.
    fn entry(value: CacheEntryValue, blob: &str) -> Entry {
        let value = encode_value(&cache_entry(value)).unwrap();
        Entry { value, blob: Some(Str::from(blob)) }
    }

    const KEY: &[u8; 32] = &[7; 32];

    /// `cache_value()` with `inputs` as its globbed inputs, each with hash 1.
    fn with_inputs(inputs: &[&str]) -> CacheEntryValue {
        let globbed_inputs =
            inputs.iter().map(|path| (RelativePathBuf::new(*path).unwrap(), 1)).collect();
        CacheEntryValue { globbed_inputs, ..cache_value() }
    }

    fn inputs(paths: &[&str]) -> BTreeMap<RelativePathBuf, u64> {
        with_inputs(paths).globbed_inputs
    }

    /// The path of an added input, which `miss` must be.
    fn added_input(miss: &CacheMiss) -> &str {
        match miss {
            CacheMiss::Changed(comparison) => match comparison.changes.as_slice() {
                [Change::File { kind: InputChangeKind::Added, path }] => path.as_str(),
                changes => panic!("expected an added input, got {changes:?}"),
            },
            miss => panic!("expected an added input, got {miss:?}"),
        }
    }

    fn read_failure(miss: CacheMiss) -> Str {
        match miss {
            CacheMiss::RemoteReadFailed(error) => vt_str::format!("{error}"),
            miss => panic!("expected a read failure, got {miss:?}"),
        }
    }

    #[test]
    fn entry_that_validates_is_restored() {
        let (hit, blob) =
            resolve(vec![entry(cache_value(), "1")], &validation(BTreeMap::new())).unwrap();
        assert_eq!(blob.as_deref(), Some("1"));
        assert_eq!(hit.entry.value.std_outputs[0].content, b"built\n");
        assert_eq!(hit.entry.value.duration, Duration::from_millis(5));
    }

    #[test]
    fn entry_that_fails_validation_is_a_mismatch() {
        let current_inputs = BTreeMap::from([(RelativePathBuf::new("src/a.txt").unwrap(), 1)]);
        let miss =
            resolve(vec![entry(cache_value(), "1")], &validation(current_inputs)).unwrap_err();
        let CacheMiss::Changed(comparison) = &miss else { panic!("{miss:?}") };
        assert!(
            matches!(
                comparison.changes.as_slice(),
                [Change::File { kind: InputChangeKind::Added, path }] if path.as_str() == "src/a.txt"
            ),
            "{miss:?}"
        );
    }

    #[test]
    fn newest_entry_that_validates_is_restored() {
        let entries = vec![entry(cache_value(), "2"), entry(cache_value(), "1")];
        let (_, blob) = resolve(entries, &validation(BTreeMap::new())).unwrap();
        assert_eq!(blob.as_deref(), Some("2"));
    }

    #[test]
    fn older_entry_that_validates_is_restored_after_newer_ones_fail() {
        let entries = vec![
            entry(with_inputs(&["src/c.txt"]), "4"),
            Entry { value: b"not a cache value".to_vec(), blob: Some(Str::from("3")) },
            entry(with_inputs(&["src/a.txt"]), "2"),
            entry(with_inputs(&["src/a.txt"]), "1"),
        ];
        let (_, blob) = resolve(entries, &validation(inputs(&["src/a.txt"]))).unwrap();
        assert_eq!(blob.as_deref(), Some("2"));
    }

    #[test]
    fn newest_entry_explains_the_miss_when_none_validates() {
        let entries = vec![entry(cache_value(), "2"), entry(with_inputs(&["src/b.txt"]), "1")];
        let miss = resolve(entries, &validation(inputs(&["src/a.txt"]))).unwrap_err();
        assert_eq!(added_input(&miss), "src/a.txt");

        let entries = vec![
            Entry { value: b"not a cache value".to_vec(), blob: None },
            entry(cache_value(), "1"),
        ];
        let miss = resolve(entries, &validation(inputs(&["src/a.txt"]))).unwrap_err();
        assert_eq!(read_failure(miss), "remote cache value is corrupt");
    }

    #[test]
    fn entry_with_another_config_explains_the_miss() {
        let mut input_config = ResolvedGlobConfig::default_auto();
        input_config.positive_globs.insert(Str::from("src/**"));
        let miss = resolve(
            vec![entry(cache_value(), "1")],
            &Validation {
                config: Arc::new(execution_config(input_config)),
                ..validation(BTreeMap::new())
            },
        )
        .unwrap_err();
        assert!(
            matches!(
                &miss,
                CacheMiss::Changed(comparison) if comparison.changes == [Change::InputConfig]
            ),
            "{miss:?}"
        );
    }

    #[test]
    fn no_match_is_a_miss_without_an_entry() {
        let miss = resolve(Vec::new(), &validation(BTreeMap::new())).unwrap_err();
        assert!(matches!(miss, CacheMiss::NotFound), "{miss:?}");
    }

    #[test]
    fn blob_that_does_not_match_the_value_is_a_read_failure() {
        let without_archive = CacheEntryValue { outputs: None, ..cache_value() };
        // Validating the entry would find a changed input, but the blob is checked
        // first.
        let validation = validation(inputs(&["src/a.txt"]));
        for (value, blob) in [(cache_value(), None), (without_archive, Some(Str::from("1")))] {
            let entry = Entry { blob, ..entry(value, "") };
            let miss = resolve(vec![entry], &validation).unwrap_err();
            assert_eq!(read_failure(miss), "remote cache entry's blob doesn't match its value");
        }
    }

    #[test]
    fn remote_key_is_the_schema_version_the_local_key_and_the_branch() {
        let key = remote_key(&[7; 32], "feat/a");
        assert_eq!(key[..4], CACHE_SCHEMA_VERSION.to_be_bytes());
        assert_eq!(key[4..36], [7; 32]);
        assert_eq!(key[36..], *b"feat/a");
    }

    /// A `read-write` remote cache at `url` without credentials.
    fn anonymous(url: &str) -> ResolvedRemoteCacheConfig {
        ResolvedRemoteCacheConfig {
            url: Arc::from(url),
            auth: RemoteCacheAuth::Anonymous,
            branches: Arc::from([Str::from("feat"), Str::from("main")]),
            upload: Some(Ok(Str::from("feat"))),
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

    /// Download the blob `name` from a server that sends `blob`, and check that
    /// the failure leaves no file behind.
    async fn failed_download(name: &str, blob: Vec<u8>) -> ReadError {
        let dir = tempfile::tempdir().unwrap();
        let cache_dir = AbsolutePathBuf::new(dir.path().to_path_buf()).unwrap();
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let remote_config =
            anonymous(&vt_str::format!("http://{}/projects/test", listener.local_addr().unwrap()));
        let server = std::thread::spawn(move || {
            serve_once(&listener, "HTTP/1.1 200 OK", &blob);
        });
        let error = clients()
            .download_archive(&remote_config, name, &cache_dir, &CancellationToken::new())
            .await
            .unwrap_err();
        assert_eq!(std::fs::read_dir(dir.path()).unwrap().count(), 0);
        server.join().unwrap();
        error
    }

    #[tokio::test]
    async fn download_without_the_hash_in_its_name_is_corrupt() {
        let name = blob_name(Sha256::new_with_prefix(b"archive bytes"));
        let error = failed_download(&name, b"other bytes".to_vec()).await;
        assert!(matches!(error, ReadError::CorruptArchive), "{error:?}");
    }

    /// Download a blob from a server that answers each attempt with one of
    /// `responses`, and check the failure and that no file is left. Returns
    /// what a fetch that gets a 404 returns next, if it's sent.
    async fn fetch_after_failed_download(
        responses: &'static [&'static [u8]],
    ) -> Result<Vec<Entry>, ReadError> {
        let dir = tempfile::tempdir().unwrap();
        let cache_dir = AbsolutePathBuf::new(dir.path().to_path_buf()).unwrap();
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let remote_config =
            anonymous(&vt_str::format!("http://{}/projects/test", listener.local_addr().unwrap()));
        let server = {
            let listener = listener.try_clone().unwrap();
            std::thread::spawn(move || {
                for response in responses {
                    serve_raw_once(&listener, response);
                }
            })
        };
        let clients = clients();
        let error = clients
            .download_archive(&remote_config, "1", &cache_dir, &CancellationToken::new())
            .await
            .unwrap_err();
        assert!(matches!(error, ReadError::Download(_)), "{error:?}");
        assert_eq!(error.to_string(), "remote cache download failed");
        assert_eq!(std::fs::read_dir(dir.path()).unwrap().count(), 0);
        server.join().unwrap();
        assert!(no_request_waiting(&listener));

        // Not joined, since the fetch may be skipped.
        std::thread::spawn(move || serve_once(&listener, "HTTP/1.1 404 Not Found", b""));
        clients.fetch(&remote_config, KEY, &CancellationToken::new()).await
    }

    /// Each attempt writes part of the archive before the connection closes.
    #[tokio::test]
    async fn download_that_is_always_cut_off_leaves_no_file_and_pauses_reads() {
        const CUT_OFF: &[u8] = b"HTTP/1.1 200 OK\r\ncontent-length: 100\r\n\r\npart";
        let fetched = fetch_after_failed_download(&[CUT_OFF; 3]).await;
        assert!(matches!(fetched, Err(ReadError::Unavailable)), "{fetched:?}");
    }

    /// The server dropped the blob after the fetch.
    #[tokio::test]
    async fn download_of_a_missing_blob_is_not_retried_and_does_not_pause_reads() {
        let fetched = fetch_after_failed_download(&[
            b"HTTP/1.1 404 Not Found\r\nvp-remote-cache-protocol: 2\r\nconnection: close\r\ncontent-length: 0\r\n\r\n",
        ])
        .await;
        assert_eq!(fetched.unwrap(), []);
    }

    /// The server announces no length, and sends more than it could store.
    #[tokio::test]
    async fn endless_download_is_stopped() {
        let dir = tempfile::tempdir().unwrap();
        let cache_dir = AbsolutePathBuf::new(dir.path().to_path_buf()).unwrap();
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let remote_config =
            anonymous(&vt_str::format!("http://{}/projects/test", listener.local_addr().unwrap()));
        let server = std::thread::spawn(move || {
            let (mut stream, _) = listener.accept().unwrap();
            assert_ne!(stream.read(&mut [0; 4096]).unwrap(), 0);
            stream.write_all(b"HTTP/1.1 200 OK\r\nconnection: close\r\n\r\n").unwrap();
            while stream.write_all(&[0; 16 * 1024]).is_ok() {}
        });
        let clients = clients();
        let error = clients
            .download_archive(&remote_config, "1", &cache_dir, &CancellationToken::new())
            .await
            .unwrap_err();
        assert_eq!(error.to_string(), "downloaded archive is larger than 64 MiB");
        assert_eq!(std::fs::read_dir(dir.path()).unwrap().count(), 0);
        // Let the client close the connection, which ends the server.
        while !server.is_finished() {
            tokio::task::yield_now().await;
        }
    }

    #[tokio::test]
    async fn cancelling_stops_a_fetch() {
        let (remote_config, requested) = serve_stalled(b"");
        let cancel_token = CancellationToken::new();

        let clients = clients();
        let fetch = clients.fetch(&remote_config, KEY, &cancel_token);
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

        let clients = clients();
        let download = clients.download_archive(&remote_config, "1", &cache_dir, &cancel_token);
        let (downloaded, ()) = tokio::join!(download, async {
            responded.await.unwrap();
            // Cancel once the file exists, so the download has started writing
            // it.
            while std::fs::read_dir(dir.path()).unwrap().next().is_none() {
                tokio::task::yield_now().await;
            }
            cancel_token.cancel();
        });
        assert!(matches!(downloaded, Err(ReadError::Cancelled)), "{downloaded:?}");
        assert_eq!(std::fs::read_dir(dir.path()).unwrap().count(), 0);
    }

    /// Prepare to upload an entry without an output archive to the remote
    /// cache that `remote_config` configures.
    fn prepare_upload(
        clients: &RemoteClients,
        remote_config: &ResolvedRemoteCacheConfig,
    ) -> Result<impl Future<Output = Result<(), UploadError>> + use<>, UploadError> {
        clients.prepare_upload(
            remote_config,
            remote_config.upload.as_ref().unwrap(),
            KEY,
            b"value".to_vec(),
            None,
        )
    }

    fn upload_error(error: &OnceLock<UploadError>) -> Option<Str> {
        error.get().map(|error| vt_str::format!("{error}"))
    }

    #[test]
    fn upload_to_an_invalid_endpoint_fails_before_it_starts() {
        let remote_config = anonymous("cache.example/projects/test");
        let Err(error) = prepare_upload(&clients(), &remote_config) else {
            panic!("an invalid endpoint should fail");
        };
        assert!(
            matches!(error, UploadError::Remote(vt_remote_cache::Error::InvalidEndpoint(_))),
            "{error:?}"
        );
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
        let clients = clients();
        let uploads = RemoteUploads::default();

        for (remote_config, message) in [
            (error_status, "HTTP status 403"),
            (unreachable, "network error"),
            (github_oidc_unavailable, "failed to authenticate"),
        ] {
            let error = Arc::new(OnceLock::new());
            uploads.spawn(prepare_upload(&clients, &remote_config).unwrap(), Arc::clone(&error));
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
            "{status_line}\r\nvp-remote-cache-protocol: 2\r\nconnection: close\r\ncontent-length: {}\r\n\r\n",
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

    #[tokio::test]
    async fn fetch_retries_transient_statuses_and_network_errors() {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let remote_config =
            anonymous(&vt_str::format!("http://{}/projects/test", listener.local_addr().unwrap()));
        let server = std::thread::spawn(move || {
            // Attempt 1: 503.
            serve_raw_once(
                &listener,
                b"HTTP/1.1 503 Service Unavailable\r\nconnection: close\r\ncontent-length: 39\r\n\r\nService unavailable (concurrency_limit)",
            );
            // Attempt 2: connection dropped mid-response (network error).
            serve_raw_once(&listener, b"HTTP/1.1 200 OK\r\ncontent-length: 100\r\n\r\n");
            // Attempt 3: 404 miss succeeds.
            serve_once(&listener, "HTTP/1.1 404 Not Found", b"");
        });

        let fetched =
            clients().fetch(&remote_config, KEY, &CancellationToken::new()).await.unwrap();
        assert_eq!(fetched, []);
        server.join().unwrap();
    }

    #[tokio::test]
    async fn download_retries_header_and_mid_stream_network_errors() {
        let dir = tempfile::tempdir().unwrap();
        let cache_dir = AbsolutePathBuf::new(dir.path().to_path_buf()).unwrap();
        let archive_bytes = b"archive bytes";
        let name = blob_name(Sha256::new_with_prefix(archive_bytes));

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
            // Attempt 3: the complete archive.
            serve_raw_once(
                &listener,
                &[
                    vt_str::format!(
                        "HTTP/1.1 200 OK\r\nconnection: close\r\ncontent-length: {}\r\n\r\n",
                        archive_bytes.len()
                    )
                    .as_bytes(),
                    archive_bytes,
                ]
                .concat(),
            );
        });

        let archive_name = clients()
            .download_archive(&remote_config, &name, &cache_dir, &CancellationToken::new())
            .await
            .unwrap();
        assert_eq!(
            std::fs::read(cache_dir.join(archive_name.as_str()).as_path()).unwrap(),
            archive_bytes
        );
        server.join().unwrap();
    }

    /// Upload an archive to a server that responds to each request in turn with
    /// one of `statuses`, or closes the connection for `None`. Returns the
    /// result and the request lines, after checking what each request carries.
    async fn upload_archive(
        statuses: &'static [Option<&'static str>],
    ) -> (Result<(), UploadError>, Vec<&'static str>) {
        let dir = tempfile::tempdir().unwrap();
        let archive = AbsolutePathBuf::new(dir.path().join("output.tar.zst")).unwrap();
        std::fs::write(archive.as_path(), b"archive bytes").unwrap();
        // The SHA-256 of `archive bytes`.
        let name = "sha256-cc9c340301ad4ba5e54aa24b442ff938d1ed84f7f32c4c5a73773c58af37bd1b";

        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let remote_config =
            anonymous(&vt_str::format!("http://{}/projects/test", listener.local_addr().unwrap()));
        let server = {
            let listener = listener.try_clone().unwrap();
            std::thread::spawn(move || {
                statuses
                    .iter()
                    .map(|status| {
                        let request = status.map_or_else(
                            || serve_raw_once(&listener, b""),
                            |status| {
                                let status_line = vt_str::format!("HTTP/1.1 {status}");
                                serve_once(&listener, &status_line, b"message")
                            },
                        );
                        let upload = vt_str::format!("PUT /projects/test/blob/{name} ");
                        if request.starts_with(upload.as_bytes()) {
                            assert!(request.ends_with(b"\r\n\r\narchive bytes"));
                            return "upload";
                        }
                        assert!(request.starts_with(b"POST /projects/test/store "));
                        let blob = vt_str::format!("vp-remote-cache-blob: {name}\r\n");
                        assert!(contains(&request, blob.as_bytes()));
                        assert!(request.ends_with(b"\r\n\r\nvalue"));
                        "store"
                    })
                    .collect()
            })
        };

        let clients = clients();
        let result = clients
            .prepare_upload(
                &remote_config,
                &Ok(Str::from("feat")),
                KEY,
                b"value".to_vec(),
                Some(archive),
            )
            .unwrap()
            .await;
        let requests = server.join().unwrap();
        assert!(no_request_waiting(&listener));
        (result, requests)
    }

    const OK: Option<&str> = Some("200 OK");
    const BUSY: Option<&str> = Some("503 Service Unavailable");
    const NOT_FOUND: Option<&str> = Some("404 Not Found");

    #[tokio::test]
    async fn retried_upload_sends_the_archive_and_the_entry_again() {
        let (result, requests) = upload_archive(&[BUSY, None, OK, BUSY, OK, OK]).await;
        result.unwrap();
        assert_eq!(requests, ["upload", "upload", "upload", "store", "upload", "store"]);
    }

    #[tokio::test]
    async fn upload_whose_blob_the_server_dropped_fails() {
        let (result, requests) = upload_archive(&[OK, NOT_FOUND]).await;
        assert_eq!(result.unwrap_err().to_string(), "HTTP status 404");
        assert_eq!(requests, ["upload", "store"]);
    }

    #[test]
    fn run_without_a_branch_uploads_nothing() {
        let mut remote_config = anonymous("http://127.0.0.1:0/projects/test");
        remote_config.upload = Some(Err(NoUploadBranch::NotOnBranch));
        let error = prepare_upload(&clients(), &remote_config).err().unwrap();
        assert_eq!(error.to_string(), "the run isn't on a branch");
    }

    #[test]
    fn entries_past_the_server_limits_are_not_uploaded() {
        let dir = tempfile::tempdir().unwrap();
        let archive = AbsolutePathBuf::new(dir.path().join("output.tar.zst")).unwrap();
        let file = File::create(archive.as_path()).unwrap();
        let clients = clients();
        let prepare = |value_size| {
            let archive = Some(archive.clone());
            let remote_config = anonymous("http://127.0.0.1:0/projects/test");
            clients
                .prepare_upload(
                    &remote_config,
                    &Ok(Str::from("feat")),
                    KEY,
                    vec![0; value_size],
                    archive,
                )
                .err()
        };

        file.set_len(MAX_BLOB_SIZE).unwrap();
        assert!(prepare(MAX_VALUE_SIZE).is_none());
        let error = prepare(MAX_VALUE_SIZE + 1).unwrap();
        assert_eq!(error.to_string(), "cache entry is larger than 4 MiB");
        file.set_len(MAX_BLOB_SIZE + 1).unwrap();
        assert_eq!(prepare(0).unwrap().to_string(), "output archive is larger than 64 MiB");
    }

    #[tokio::test]
    async fn non_retryable_statuses_fail_without_retrying() {
        for status_line in [
            "HTTP/1.1 400 Bad Request",
            "HTTP/1.1 401 Unauthorized",
            "HTTP/1.1 403 Forbidden",
            "HTTP/1.1 413 Payload Too Large",
            "HTTP/1.1 501 Not Implemented",
        ] {
            let listener = TcpListener::bind("127.0.0.1:0").unwrap();
            let remote_config = anonymous(&vt_str::format!(
                "http://{}/projects/test",
                listener.local_addr().unwrap()
            ));
            let server = {
                let listener = listener.try_clone().unwrap();
                std::thread::spawn(move || serve_once(&listener, status_line, b"nope"))
            };

            let clients = clients();
            let error = prepare_upload(&clients, &remote_config).unwrap().await.unwrap_err();
            assert!(matches!(error, UploadError::Remote(_)), "{status_line}: {error:?}");
            server.join().unwrap();
            assert!(no_request_waiting(&listener), "{status_line} should not retry");
        }
    }

    /// An upload that failed after its retries, and a read that got a `429`, each
    /// pause only the operations of their kind.
    #[tokio::test]
    async fn reads_and_uploads_pause_separately() {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let remote_config =
            anonymous(&vt_str::format!("http://{}/projects/test", listener.local_addr().unwrap()));
        let server = {
            let listener = listener.try_clone().unwrap();
            std::thread::spawn(move || {
                for _ in 0..=RetryPolicy::UPLOAD.max_retries {
                    serve_once(&listener, "HTTP/1.1 503 Service Unavailable", b"down");
                }
                serve_once(&listener, "HTTP/1.1 404 Not Found", b"");
                serve_once(&listener, "HTTP/1.1 429 Too Many Requests", b"");
            })
        };

        let clients = clients();
        let upload = async || prepare_upload(&clients, &remote_config).unwrap().await;
        let fetch = async || clients.fetch(&remote_config, KEY, &CancellationToken::new()).await;
        assert!(matches!(upload().await, Err(UploadError::Remote(_))));
        assert!(matches!(upload().await, Err(UploadError::Unavailable)));
        assert_eq!(fetch().await.unwrap(), []);
        assert!(matches!(fetch().await, Err(ReadError::Fetch(_))));
        let error = fetch().await.unwrap_err();
        assert!(matches!(error, ReadError::Unavailable), "{error:?}");
        assert_eq!(error.to_string(), "remote cache temporarily unavailable");
        server.join().unwrap();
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

        let clients = clients();
        let mut tasks = Vec::with_capacity(total_stores);
        for _ in 0..total_stores {
            let upload = prepare_upload(&clients, &remote_config).unwrap();
            tasks.push(tokio::spawn(upload));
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

        let clients = clients();
        let uploads = RemoteUploads::default();
        let mut errors = Vec::with_capacity(total);
        for _ in 0..total {
            let error = Arc::new(OnceLock::new());
            uploads.spawn(prepare_upload(&clients, &remote_config).unwrap(), Arc::clone(&error));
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

        let clients = clients();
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
        assert_eq!(err.retry_hint(), RetryHint::GiveUp);
    }
}
