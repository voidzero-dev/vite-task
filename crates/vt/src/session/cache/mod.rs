//! Execution cache for storing and retrieving cached command results.

mod archive;
pub mod display;
mod entries;
mod local;
pub mod remote;
mod validation;

use std::{
    collections::{BTreeMap, BTreeSet},
    fmt::Display,
    fs::File,
    future, mem,
    panic::{self, AssertUnwindSafe},
    sync::{Arc, OnceLock},
    task::{Context, Poll, Waker},
    time::{Duration, Instant},
};

// Re-export display functions for convenience
pub use display::{format_cache_status_inline, format_change};
use rusqlite::OptionalExtension as _;
use serde::{Deserialize, Serialize};
use tokio::sync::oneshot;
use tokio_util::sync::CancellationToken;
use vt_casefold::EnvName;
use vt_glob::path::PathGlobSet;
use vt_graph::config::ResolvedGlobConfig;
use vt_path::{AbsolutePath, RelativePathBuf};
use vt_plan::{
    cache_metadata::{CacheMetadata, ExecutionCacheKey, SpawnFingerprint},
    remote_cache::{RemoteCacheAccess, ResolvedRemoteCacheConfig},
};
use vt_remote_cache::{Fetched, TlsConfig};
use vt_str::Str;
use wincode::{
    SchemaRead, SchemaReadOwned, SchemaWrite,
    config::Configuration,
    error::{ReadResult, WriteResult},
};

pub use self::remote::NO_BACKOFF_ENV as REMOTE_CACHE_NO_BACKOFF_ENV;
use self::{
    local::Local,
    remote::{ReadError, RemoteClients, RemoteUploads, UploadError},
    validation::Validation,
};
use super::{
    event::RunKind,
    execute::{
        fingerprint::PostRunFingerprint, fingerprint_reader::FingerprintReader,
        ignored_paths::relative_cache_root, pipe::StdOutput,
    },
};

const TASK_CACHE_PREALLOCATION_SIZE_LIMIT: usize = 256 * 1024 * 1024;
type TaskCacheConfig = Configuration<true, TASK_CACHE_PREALLOCATION_SIZE_LIMIT>;
const TASK_CACHE_CONFIG: TaskCacheConfig =
    Configuration::default().with_preallocation_size_limit::<TASK_CACHE_PREALLOCATION_SIZE_LIMIT>();

fn serialize_cache<T>(value: &T) -> WriteResult<Vec<u8>>
where
    T: SchemaWrite<TaskCacheConfig, Src = T> + ?Sized,
{
    wincode::config::serialize(value, TASK_CACHE_CONFIG)
}

fn deserialize_cache<T>(bytes: &[u8]) -> ReadResult<T>
where
    T: SchemaReadOwned<TaskCacheConfig, Dst = T>,
{
    wincode::config::deserialize_exact(bytes, TASK_CACHE_CONFIG)
}

/// Decode a value from the local database. One that doesn't decode counts as
/// not there.
fn decode_stored<T>(bytes: &[u8]) -> Option<T>
where
    T: SchemaReadOwned<TaskCacheConfig, Dst = T>,
{
    deserialize_cache(bytes)
        .inspect_err(|err| tracing::debug!(?err, "skipped a local cache entry that doesn't decode"))
        .ok()
}

/// How an execution is configured: the command it spawns, and its input and
/// output configuration.
///
/// Entries are stored under the config of their execution, so reverting an env
/// change can still hit the old entry.
#[derive(Debug, SchemaWrite, SchemaRead, PartialEq, Eq, Clone)]
pub struct ExecutionConfig {
    /// The spawn fingerprint (command, args, cwd, envs)
    pub spawn_fingerprint: SpawnFingerprint,
    /// Resolved input configuration that affects cache behavior.
    /// Glob patterns are workspace-root-relative.
    pub input_config: ResolvedGlobConfig,
    /// Resolved output configuration that affects cache restoration.
    /// Glob patterns are workspace-root-relative.
    pub output_config: ResolvedGlobConfig,
}

impl ExecutionConfig {
    fn from_metadata(cache_metadata: &CacheMetadata) -> Self {
        Self {
            spawn_fingerprint: cache_metadata.spawn_fingerprint.clone(),
            input_config: cache_metadata.input_config.clone(),
            output_config: cache_metadata.output_config.clone(),
        }
    }
}

/// Cached execution result for a task.
///
/// Contains the post-run fingerprint (from fspy), captured outputs,
/// execution duration, and explicit input file hashes.
#[derive(Debug, SchemaWrite, SchemaRead)]
struct CacheEntryValue {
    pub post_run_fingerprint: PostRunFingerprint,
    pub std_outputs: Arc<[StdOutput]>,
    pub duration: Duration,
    /// Hashes of explicit input files computed from positive globs.
    /// Files matching negative globs are already filtered out.
    /// Path is relative to workspace root, value is `xxHash3_64` of file content.
    /// Stored in the value (not the key) so changes can be detected and reported.
    pub globbed_inputs: BTreeMap<RelativePathBuf, u64>,
    /// Filename of the output archive (e.g. `{uuid}.tar.zst`) stored alongside
    /// `cache.db` in the cache directory. `None` if no output files were produced.
    pub output_archive: Option<Str>,
}

/// A finished run to cache. How it's stored is up to the cache.
#[derive(Debug)]
pub struct FinishedRun {
    pub post_run_fingerprint: PostRunFingerprint,
    /// The terminal output, which a hit replays.
    pub std_outputs: Vec<StdOutput>,
    pub duration: Duration,
    /// Hashes of the files that the input globs matched before the run.
    pub globbed_inputs: BTreeMap<RelativePathBuf, u64>,
    /// The output files, sorted, which a hit restores. Files that no longer
    /// exist are skipped.
    pub output_files: Vec<RelativePathBuf>,
    /// The folders to restore without their contents, sorted.
    pub output_folders: Vec<RelativePathBuf>,
}

#[derive(Debug)]
pub struct ExecutionCache {
    local: Local,
    remote_clients: RemoteClients,
    uploads: RemoteUploads,
    finish_order: Arc<FinishOrder>,
    fingerprint_reader: Arc<FingerprintReader>,
}

/// What `vp run -vv` shows of a cached run: everything it depends on, changed
/// or not, and its outputs.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct BaselineDetails {
    /// The env names it depends on, sorted: its `cache.env`, and those that
    /// runner-aware tools read or matched with a tracked query.
    pub envs: Vec<Str>,
    /// Its inputs, by path, with what is checked: the files it matched or
    /// read, the folders it opened, and the paths it found missing.
    pub inputs: BTreeMap<RelativePathBuf, BaselinePath>,
    /// The output files a hit restores. `None` when its archive couldn't be
    /// read.
    pub outputs: Option<BaselineOutputs>,
}

/// The output files of a cached run, which a hit restores.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum BaselineOutputs {
    /// The files, sorted. Empty when the run has no outputs.
    Listed(Vec<Str>),
    /// The run has outputs, but in an archive in the remote cache that wasn't
    /// downloaded, as in a dry run, so they can't be listed.
    NotDownloaded,
}

/// The files in the output archive at `path`, or `None` if it can't be read.
fn list_outputs(path: &AbsolutePath) -> Option<BaselineOutputs> {
    archive::list_output_files(path)
        .inspect_err(|err| tracing::debug!(?err, "failed to list the outputs"))
        .ok()
        .map(BaselineOutputs::Listed)
}

/// What a cached run recorded of a path it depends on.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum BaselinePath {
    /// A file, with a hash of its content. The task rewrites a file that may
    /// be missing.
    File { hash: u64, may_be_missing: bool },
    /// A folder, with its entries, sorted, if the task listed it. The task
    /// creates a folder that may be missing.
    Dir { entries: Option<Vec<Str>>, may_be_missing: bool },
    /// A path the task looked for and didn't find.
    Missing,
    /// Something that couldn't be opened, such as a socket. The task creates
    /// one that may be missing.
    Unopenable { may_be_missing: bool },
}

/// A cache hit: the entry to replay, and the cache it came from.
#[derive(Debug)]
pub struct CacheHit {
    value: CacheEntryValue,
    /// The entry's output archive, opened by [`Self::open_archive`] for
    /// [`ExecutionCache::restore`] to take. `None` without outputs, and for a
    /// remote hit in a dry run, which doesn't download them.
    archive: Option<File>,
    pub source: CacheHitSource,
    /// With `vp run -vv`, what the entry depends on and its outputs.
    pub baseline: Option<Arc<BaselineDetails>>,
}

impl CacheHit {
    /// How long the cached run took.
    pub const fn duration(&self) -> Duration {
        self.value.duration
    }

    /// The cached run's terminal output, to replay.
    pub fn std_outputs(&self) -> &[StdOutput] {
        &self.value.std_outputs
    }

    /// Open the output archive in the cache folder `dir`, so that the hit can
    /// be restored even if another `vp run` deletes the archive meanwhile. If
    /// it can't be opened, the entry counts as not there.
    ///
    /// Lookups call this last, and then the hit is restored without waiting
    /// for anything. Otherwise, a run whose tasks hit together could reach the
    /// limit of open files.
    fn open_archive(self, dir: &AbsolutePath) -> Result<Self, CacheMiss> {
        let Some(name) = &self.value.output_archive else {
            return Ok(self);
        };
        match File::open(dir.join(name.as_str())) {
            Ok(archive) => Ok(Self { archive: Some(archive), ..self }),
            Err(err) => {
                tracing::debug!(?err, "skipped a cache entry without its archive");
                Err(CacheMiss::NotFound)
            }
        }
    }

    /// Whether [`ExecutionCache::restore`] has outputs to restore.
    pub const fn restores_outputs(&self) -> bool {
        self.value.output_archive.is_some()
    }
}

/// The cache a hit came from.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
pub enum CacheHitSource {
    /// The local cache.
    #[default]
    Local,
    /// The remote cache. The entry is recorded locally once its outputs are
    /// restored.
    Remote,
}

#[derive(Debug, Clone)]
pub enum CacheMiss {
    NotFound,
    /// The cache has a run of the task to compare with, and it differs.
    Changed(Comparison),
    /// Reading the remote cache failed, and the local cache has no entry for
    /// the task.
    RemoteReadFailed(Arc<ReadError>),
}

/// How the current execution differs from the cached run a lookup compared
/// it with.
#[derive(Debug, Clone)]
pub struct Comparison {
    /// Every difference found, sorted by kind, then by name or path, never
    /// empty. Command, config and env changes are complete. Without `-v`, the
    /// file check stops at the first changed file it finds, so at most one
    /// file is listed.
    pub changes: Vec<Change>,
    /// How long the cached run took. `None` when the command, config or env
    /// changed: then only the execution config of the task's previous
    /// cached run is compared, not the run itself.
    pub baseline_duration: Option<Duration>,
    /// Other files may have changed too: the file check stopped at the first
    /// changed file, or, after a command, config or env change, didn't run.
    pub changes_partial: bool,
    /// With `vp run -vv`, what the cached run depends on and its outputs.
    /// `None` after a command, config or env change, when only the previous
    /// run's execution config is compared.
    pub baseline: Option<Arc<BaselineDetails>>,
}

impl Comparison {
    /// Sort `changes` and drop duplicates, such as an env var that two
    /// tracked queries match. Of two duplicates, the one found first is kept.
    fn new(
        mut changes: Vec<Change>,
        baseline_duration: Option<Duration>,
        changes_partial: bool,
    ) -> Self {
        changes.sort_by(|a, b| a.order_key().cmp(&b.order_key()));
        changes.dedup_by(|a, b| a.order_key() == b.order_key());
        Self { changes, baseline_duration, changes_partial, baseline: None }
    }

    /// The miss for a task whose previous cached run was configured as
    /// `old_config`: only the configs are compared, so the files and tracked
    /// envs aren't checked.
    fn of_config(old_config: &ExecutionConfig, current_config: &ExecutionConfig) -> Self {
        Self::new(old_config.changes_to(current_config), None, true)
    }

    /// The comparison, with `baseline` describing the cached run.
    fn with_baseline(self, baseline: Option<Arc<BaselineDetails>>) -> Self {
        Self { baseline, ..self }
    }
}

/// One difference between the current execution and the cached run it's
/// compared with.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum Change {
    /// The program the command runs changed. Each is the program as the
    /// cache records it: its path inside the workspace, or just its name
    /// outside it.
    Program { from: Str, to: Str },
    /// The command's arguments changed.
    Args { from: Arc<[Str]>, to: Arc<[Str]> },
    /// The directory the command runs in changed. Each is relative to the
    /// workspace root.
    Cwd { from: RelativePathBuf, to: RelativePathBuf },
    /// The task's `input` setting changed.
    InputConfig,
    /// The task's `output` setting changed.
    OutputConfig,
    /// A name was added to the task's `untrackedEnv` setting.
    UntrackedEnvAdded { name: Str },
    /// A name was removed from the task's `untrackedEnv` setting.
    UntrackedEnvRemoved { name: Str },
    /// An env var was added, removed, or changed value.
    Env { mismatch: EnvMismatch, source: EnvSource },
    /// An input file or folder was added, removed, or modified.
    File { kind: InputChangeKind, path: RelativePathBuf },
}

impl Change {
    /// The order changes are listed in: by kind in the order of the
    /// variants, then by name or path, then by how it changed. Env names
    /// compare by the platform's rules, so on Windows a tool's `getEnv('a')`
    /// and a query matching `A` name the same env.
    fn order_key(&self) -> (u8, OrderName<'_>, u8) {
        let exact = OrderName::Exact;
        match self {
            Self::Program { .. } => (0, exact(""), 0),
            Self::Args { .. } => (1, exact(""), 0),
            Self::Cwd { .. } => (2, exact(""), 0),
            Self::InputConfig => (3, exact(""), 0),
            Self::OutputConfig => (4, exact(""), 0),
            Self::UntrackedEnvAdded { name } => (5, exact(name), 0),
            Self::UntrackedEnvRemoved { name } => (5, exact(name), 1),
            Self::Env { mismatch, .. } => {
                let how = match mismatch {
                    EnvMismatch::Added { .. } => 0,
                    EnvMismatch::Removed { .. } => 1,
                    EnvMismatch::Changed { .. } => 2,
                };
                (6, OrderName::Env(EnvName::new(mismatch.name().as_str())), how)
            }
            Self::File { kind, path } => {
                let how = match kind {
                    InputChangeKind::ContentModified => 0,
                    InputChangeKind::Added => 1,
                    InputChangeKind::Removed => 2,
                };
                (7, exact(path.as_str()), how)
            }
        }
    }
}

/// A change's name or path, as [`Change::order_key`] compares it.
#[derive(PartialEq, Eq, PartialOrd, Ord)]
enum OrderName<'a> {
    Exact(&'a str),
    Env(EnvName<&'a str>),
}

/// How far a cache lookup checks a cached run's files.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FileCheck {
    /// Stop at the first changed file, which is enough to know it's a miss.
    First,
    /// Check every file, so the miss lists every change (`vp run -v`).
    All,
    /// Check every file, and describe the cached run: everything it depends
    /// on, changed or not, and its outputs (`vp run -vv`).
    AllAndBaseline,
}

impl FileCheck {
    /// The check that `-v` given `verbose` times asks for.
    #[must_use]
    pub const fn from_verbosity(verbose: u8) -> Self {
        match verbose {
            0 => Self::First,
            1 => Self::All,
            _ => Self::AllAndBaseline,
        }
    }
}

/// Where the cache records an env var.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum EnvSource {
    /// The task's `cache.env` names it, so its value is part of the cache
    /// key.
    Fingerprinted,
    /// A runner-aware tool read it with `tracked: true`, by name or with a
    /// query.
    Tracked,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum InputChangeKind {
    /// File content changed but path is the same
    ContentModified,
    /// New file or folder added
    Added,
    /// Existing file or folder removed
    Removed,
}

/// A single env var difference between a stored fingerprint and the current
/// environment.
///
/// The canonical shape for an env change wherever one is detected and
/// reported. The [`Display`] impl is the single source of the user-facing
/// wording.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum EnvMismatch {
    /// Set now, but absent from the stored fingerprint.
    Added { name: Str },
    /// In the stored fingerprint, but unset now.
    Removed { name: Str },
    /// Present on both sides with different values.
    Changed { name: Str },
}

impl EnvMismatch {
    /// The name of the env var that diverged.
    #[must_use]
    pub const fn name(&self) -> &Str {
        match self {
            Self::Added { name } | Self::Removed { name } | Self::Changed { name } => name,
        }
    }

    /// Compare a stored env value against the current one, returning the
    /// mismatch if they differ. `None` on either side means the env is unset
    /// there; two unset or two equal values are not a mismatch.
    #[must_use]
    pub fn compare<T: Eq>(name: &Str, stored: Option<&T>, current: Option<&T>) -> Option<Self> {
        match (stored, current) {
            (None, Some(_)) => Some(Self::Added { name: name.clone() }),
            (Some(_), None) => Some(Self::Removed { name: name.clone() }),
            (Some(old_value), Some(new_value)) if old_value != new_value => {
                Some(Self::Changed { name: name.clone() })
            }
            _ => None,
        }
    }

    /// Every env added, removed or changed between `stored` and `current`, in
    /// name order: those in `stored` first, then those only in `current`.
    pub fn diff<'a, T: Eq>(
        stored: &'a BTreeMap<Str, T>,
        current: &'a BTreeMap<Str, T>,
    ) -> impl Iterator<Item = Self> + 'a {
        let added = current.keys().filter(|name| !stored.contains_key(*name));
        stored
            .keys()
            .chain(added)
            .filter_map(|name| Self::compare(name, stored.get(name), current.get(name)))
    }
}

impl Display for EnvMismatch {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Added { name } => write!(f, "env '{name}' added"),
            Self::Removed { name } => write!(f, "env '{name}' removed"),
            Self::Changed { name } => write!(f, "env '{name}' changed"),
        }
    }
}

/// Split a relative path into `(parent_dir, filename)`.
/// Returns `None` for the parent if the path has no `/` separator.
pub fn split_path(path: &str) -> (Option<&str>, &str) {
    match path.rsplit_once('/') {
        Some((parent, filename)) => (Some(parent), filename),
        None => (None, path),
    }
}

/// On-disk schema version of the cache database.
///
/// Bump this whenever the database layout (table structure, serialization
/// format, or fingerprint semantics) changes in an incompatible way.
///
/// The version is encoded *only* in the cache directory name (see
/// [`cache_schema_dir_name`], e.g. `v14`); there is no in-database version
/// marker. Keying the storage location on this version means Vite+ builds that
/// pin different schema versions never open each other's database: each keeps
/// its own cache warm across branch switches, and a cache from a different
/// version is simply ignored (it lives in a directory this build never looks
/// at) rather than aborting the run. Bumping the version starts a fresh cache.
const CACHE_SCHEMA_VERSION: u32 = 25;

/// Name of the per-version subdirectory (e.g. `v14`) under the task-cache
/// directory that holds the database and output archives for the current
/// [`CACHE_SCHEMA_VERSION`].
pub fn cache_schema_dir_name() -> Str {
    vt_str::format!("v{CACHE_SCHEMA_VERSION}")
}

impl ExecutionCache {
    /// Run `work` on rayon's global thread pool, in the current span, and wait
    /// for it until `cancel_token` is cancelled.
    ///
    /// The scheduler polls every task's future on one thread, so file and CPU
    /// work done there, such as hashing a task's inputs or checking a cache
    /// entry, holds up every other task until it's done. Run there, the cache
    /// lookups of tasks that become ready together would run one after
    /// another.
    ///
    /// The pool is rayon's rather than tokio's blocking threads because
    /// checking an entry already hashes its inferred inputs in parallel on it,
    /// and a pool thread takes part in that work instead of waiting for it.
    ///
    /// Results are taken in the order their work finished, whichever task the
    /// scheduler polls first (see [`FinishOrder`]). With one thread
    /// (`RAYON_NUM_THREADS=1`, as in the e2e tests), work finishes in the order
    /// it's submitted, so tasks that become ready together start in the same
    /// order every run.
    ///
    /// Returns `None` if `cancel_token` is cancelled first. Work that hasn't
    /// started then doesn't run, and work that's already running finishes in
    /// the background with its result dropped, so it must have no effects that
    /// outlive it. If `work` panics, the panic is resumed here.
    pub async fn run_off_thread<T: Send + 'static>(
        &self,
        cancel_token: &CancellationToken,
        work: impl FnOnce() -> T + Send + 'static,
    ) -> Option<T> {
        run_off_thread(&self.finish_order, cancel_token, work, rayon::spawn_fifo).await
    }
}

/// [`ExecutionCache::run_off_thread`], with `submit` starting the job that
/// runs `work`.
async fn run_off_thread<T: Send + 'static>(
    order: &Arc<FinishOrder>,
    cancel_token: &CancellationToken,
    work: impl FnOnce() -> T + Send + 'static,
    submit: impl FnOnce(Box<dyn FnOnce() + Send>),
) -> Option<T> {
    if cancel_token.is_cancelled() {
        return None;
    }
    let span = tracing::Span::current();
    let (sender, receiver) = oneshot::channel();
    let order = Arc::clone(order);
    submit(Box::new(move || {
        if sender.is_closed() {
            return;
        }
        // A panic in a job would abort the process, so it's sent to the
        // waiting task instead.
        let result = panic::catch_unwind(AssertUnwindSafe(|| span.in_scope(work)));
        let _ = sender.send(Finished::new(order, result));
    }));
    // The job sends a result unless the receiver is dropped first.
    let mut finished = cancel_token.run_until_cancelled(receiver).await?.ok()?;
    cancel_token.run_until_cancelled(future::poll_fn(|cx| finished.take_turn(cx))).await?;
    match finished.result.take()? {
        Ok(output) => Some(output),
        Err(panic) => panic::resume_unwind(panic),
    }
}

/// The order in which off-thread work finished.
///
/// The scheduler can poll a task before another one whose work finished
/// first: a graph nested in a task polls itself again right after polling
/// all of its tasks, and so goes ahead of the tasks around it in the queue.
/// So each finished job takes a ticket, and a result is taken only once the
/// results with earlier tickets have been taken or dropped. A task only waits
/// for results that already exist, and each of those is taken by its task,
/// which its arrival woke, or dropped with it.
#[derive(Debug, Default)]
struct FinishOrder(std::sync::Mutex<FinishOrderState>);

#[derive(Debug, Default)]
struct FinishOrderState {
    /// How many tickets finished jobs have taken.
    tickets: u64,
    /// The ticket whose result is taken next.
    next: u64,
    /// Tickets after `next` whose results were dropped before their turn.
    dropped: BTreeSet<u64>,
    /// The tasks holding a result whose turn hasn't come.
    waiting: Vec<Waker>,
}

impl FinishOrder {
    fn lock(&self) -> std::sync::MutexGuard<'_, FinishOrderState> {
        self.0.lock().unwrap_or_else(std::sync::PoisonError::into_inner)
    }

    /// Ends the current turn and wakes the waiting tasks to check whether
    /// theirs has come.
    fn end_turn(mut guard: std::sync::MutexGuard<'_, FinishOrderState>) {
        let state = &mut *guard;
        state.next += 1;
        while state.dropped.remove(&state.next) {
            state.next += 1;
        }
        let waiting = mem::take(&mut state.waiting);
        drop(guard);
        for waker in waiting {
            waker.wake();
        }
    }
}

/// The result of a finished job, with its ticket in [`FinishOrder`].
struct Finished<T> {
    order: Arc<FinishOrder>,
    ticket: u64,
    /// `None` once taken.
    result: Option<T>,
}

impl<T> Finished<T> {
    fn new(order: Arc<FinishOrder>, result: T) -> Self {
        let ticket = {
            let mut state = order.lock();
            state.tickets += 1;
            state.tickets - 1
        };
        Self { order, ticket, result: Some(result) }
    }

    /// Ready once this result's turn has come, which ends it.
    fn take_turn(&self, cx: &Context<'_>) -> Poll<()> {
        let mut state = self.order.lock();
        if state.next == self.ticket {
            FinishOrder::end_turn(state);
            return Poll::Ready(());
        }
        state.waiting.push(cx.waker().clone());
        drop(state);
        Poll::Pending
    }
}

impl<T> Drop for Finished<T> {
    /// A result dropped before its turn gives the turn up.
    fn drop(&mut self) {
        if self.result.is_none() {
            return;
        }
        let mut state = self.order.lock();
        if state.next == self.ticket {
            FinishOrder::end_turn(state);
        } else {
            state.dropped.insert(self.ticket);
        }
    }
}

impl ExecutionCache {
    pub fn load_from_path(path: &AbsolutePath) -> anyhow::Result<Self> {
        Self::load_from_path_with_remote(path, false, TlsConfig::default)
    }

    /// Load the cache at `path`, creating the folder. The database in it is
    /// opened on first use. Remote cache requests skip backoff
    /// between retries if `no_backoff` is set, and verify certificates as the
    /// settings from `tls` configure. `tls` is called once, when the first
    /// remote cache client is created.
    #[tracing::instrument(level = "debug", skip_all)]
    pub fn load_from_path_with_remote(
        path: &AbsolutePath,
        no_backoff: bool,
        tls: impl FnOnce() -> TlsConfig + Send + 'static,
    ) -> anyhow::Result<Self> {
        tracing::info!("Creating task cache directory at {}", path.as_path().display());
        std::fs::create_dir_all(path)?;

        Ok(Self {
            local: Local::new(path.to_absolute_path_buf()),
            remote_clients: RemoteClients::new(no_backoff, tls),
            uploads: RemoteUploads::default(),
            finish_order: Arc::default(),
            fingerprint_reader: Arc::default(),
        })
    }

    /// The folder that holds the database and the output archives.
    pub fn dir(&self) -> &AbsolutePath {
        self.local.dir()
    }

    /// Reads the fingerprints of every task's inputs, both to look entries up
    /// and to save them.
    pub const fn fingerprint_reader(&self) -> &Arc<FingerprintReader> {
        &self.fingerprint_reader
    }

    #[tracing::instrument]
    pub async fn save(self) -> anyhow::Result<()> {
        // do some cleanup in the future
        Ok(())
    }

    /// Try to hit cache by looking up the cache entry key and validating inputs.
    /// Returns `Ok(Some(Ok(cache_hit)))` on cache hit, `Ok(Some(Err(cache_miss)))`
    /// on miss. An entry that doesn't decode, or whose output archive can't be
    /// opened, counts as not there.
    ///
    /// After a local miss, the remote cache is queried if the task has one. A
    /// remote hit has its output archive downloaded into [`Self::dir`], is
    /// recorded locally by [`Self::restore`], and is never uploaded. If the
    /// local cache has an entry for the task, its miss reason is kept.
    /// Otherwise the reason comes from the remote cache.
    ///
    /// Entries are decoded and validated on rayon's pool, as
    /// [`Self::run_off_thread`] describes, so other tasks' lookups don't wait
    /// for them. The lookup stops when `cancel_token` is cancelled. A cancelled
    /// remote request or check is a [`ReadError::Cancelled`] miss, and a
    /// cancelled check of the local entry returns `Ok(None)`. Either way the
    /// task doesn't start, so nothing is reported.
    ///
    /// A dry run (`RunKind::Dry`) writes nothing: a local hit isn't recorded,
    /// and a remote hit's archive isn't downloaded. `file_check` says how many
    /// changed files a miss lists.
    #[tracing::instrument(level = "debug", skip_all)]
    pub async fn try_hit(
        &self,
        cache_metadata: &CacheMetadata,
        globbed_inputs: &Arc<BTreeMap<RelativePathBuf, u64>>,
        workspace_root: &Arc<AbsolutePath>,
        run_kind: RunKind,
        file_check: FileCheck,
        cancel_token: &CancellationToken,
    ) -> anyhow::Result<Option<Result<CacheHit, CacheMiss>>> {
        let execution_config = ExecutionConfig::from_metadata(cache_metadata);
        let validation = Validation {
            reader: Arc::clone(&self.fingerprint_reader),
            unfiltered_envs: Arc::clone(&cache_metadata.unfiltered_envs),
            globbed_inputs: Arc::clone(globbed_inputs),
            // Part of the key, so the same as when the entry was created.
            input_negative_globs: Arc::new(
                PathGlobSet::new(&cache_metadata.input_config.negative_globs)?.into_owned(),
            ),
            workspace_root: Arc::clone(workspace_root),
            cache_root: relative_cache_root(self.dir(), workspace_root),
            file_check,
            dir: self.dir().to_absolute_path_buf(),
        };

        let start = Instant::now();
        let Some(local_lookup) = self
            .try_hit_local(cache_metadata, &execution_config, &validation, run_kind, cancel_token)
            .await?
        else {
            return Ok(None);
        };
        tracing::debug!(
            outcome = match &local_lookup {
                Ok(_) => "hit",
                Err(CacheMiss::NotFound) => "not_found",
                Err(_) => "mismatch",
            },
            elapsed = ?start.elapsed(),
            "looked up the local cache"
        );
        let local_miss = match local_lookup {
            Ok(hit) => return Ok(Some(Ok(hit))),
            Err(miss) => miss,
        };
        #[expect(
            clippy::manual_let_else,
            reason = "naming every access mode makes adding one a compile error here"
        )]
        let remote_config = match &cache_metadata.remote_cache {
            Some(
                remote_config @ ResolvedRemoteCacheConfig {
                    access: RemoteCacheAccess::Read | RemoteCacheAccess::ReadWrite,
                    ..
                },
            ) => remote_config,
            None => return Ok(Some(Err(local_miss))),
        };
        let start = Instant::now();
        let remote_lookup = self
            .try_hit_remote(
                remote_config,
                cache_metadata,
                &execution_config,
                &validation,
                run_kind,
                cancel_token,
            )
            .await?;
        tracing::debug!(
            outcome = match &remote_lookup {
                Ok(_) => "hit",
                Err(CacheMiss::NotFound) => "not_found",
                Err(CacheMiss::Changed(_)) => "mismatch",
                Err(CacheMiss::RemoteReadFailed(_)) => "read_failed",
            },
            elapsed = ?start.elapsed(),
            "looked up the remote cache"
        );
        let remote_miss = match remote_lookup {
            Ok(hit) => return Ok(Some(Ok(hit))),
            Err(miss) => miss,
        };
        Ok(Some(Err(match local_miss {
            CacheMiss::NotFound => remote_miss,
            local_miss => local_miss,
        })))
    }

    /// Look up the local entry under `execution_config` and validate it with
    /// `validation`, and open its output archive. Returns `None` if
    /// `cancel_token` is cancelled while the entry is checked.
    async fn try_hit_local(
        &self,
        cache_metadata: &CacheMetadata,
        execution_config: &ExecutionConfig,
        validation: &Validation,
        run_kind: RunKind,
        cancel_token: &CancellationToken,
    ) -> anyhow::Result<Option<Result<CacheHit, CacheMiss>>> {
        let execution_cache_key = &cache_metadata.execution_cache_key;

        // Try to find the cache entry by key (spawn fingerprint + input config)
        if let Some(value_blob) = self.get_cache_entry_blob(execution_config).await? {
            let (validation, config) = (validation.clone(), execution_config.clone());
            let Some(checked) = self
                .run_off_thread(cancel_token, move || {
                    let value = decode_stored(&value_blob).ok_or(CacheMiss::NotFound)?;
                    validation.check(&config, value, CacheHitSource::Local)
                })
                .await
            else {
                return Ok(None);
            };
            match checked {
                Ok(hit) => {
                    // Associate the execution key to the cache entry key if not already,
                    // so that next time we can find it and report what changed
                    if run_kind == RunKind::Real {
                        self.upsert_task_fingerprint(execution_cache_key, execution_config).await?;
                    }
                    return Ok(Some(hit.open_archive(self.dir())));
                }
                // It doesn't decode.
                Err(CacheMiss::NotFound) => {}
                Err(miss) => return Ok(Some(Err(miss))),
            }
        }

        // No usable entry with the current cache entry key,
        // check if execution key maps to a different cache entry key
        if let Some(old_config) = self.get_cache_key_by_execution_key(execution_cache_key).await?
            && old_config != *execution_config
        {
            return Ok(Some(Err(CacheMiss::Changed(Comparison::of_config(
                &old_config,
                execution_config,
            )))));
        }

        Ok(Some(Err(CacheMiss::NotFound)))
    }

    /// Fetch the entry from the remote cache that `remote_config` configures.
    /// An exact entry that passes validation is a hit once its output archive
    /// is downloaded, or right away in a dry run.
    /// A fallback entry, a failed validation, or a failed read is a miss. The
    /// fetched entries are checked off the scheduler's thread.
    async fn try_hit_remote(
        &self,
        remote_config: &ResolvedRemoteCacheConfig,
        cache_metadata: &CacheMetadata,
        execution_config: &ExecutionConfig,
        validation: &Validation,
        run_kind: RunKind,
        cancel_token: &CancellationToken,
    ) -> anyhow::Result<Result<CacheHit, CacheMiss>> {
        let start = Instant::now();
        let fetched = self
            .remote_clients
            .fetch(
                remote_config,
                execution_config,
                &cache_metadata.execution_cache_key,
                cancel_token,
            )
            .await;
        let (outcome, entries) = match &fetched {
            Ok(Some(Fetched::Exact { entries })) => ("exact", entries.len()),
            Ok(Some(Fetched::Fallback { .. })) => ("fallback", 0),
            Ok(None) => ("not_found", 0),
            Err(_) => ("failed", 0),
        };
        tracing::debug!(
            outcome,
            entries,
            error = fetched.as_ref().err().map(tracing::field::debug),
            elapsed = ?start.elapsed(),
            "fetched from the remote cache"
        );
        let (config, validation) = (execution_config.clone(), validation.clone());
        let resolved = self
            .run_off_thread(cancel_token, move || remote::resolve(fetched, &config, &validation))
            .await;
        let (hit, blob_id) = match resolved {
            Some(Ok(valid)) => valid,
            Some(Err(miss)) => return Ok(Err(miss)),
            None => return Ok(Err(ReadError::Cancelled.into_miss())),
        };
        // `resolve` checks that the entry has an archive exactly when it has a
        // blob to download, so the hit a dry run shows says whether it restores
        // outputs.
        if run_kind == RunKind::Dry {
            return Ok(Ok(hit));
        }

        let output_archive = match blob_id {
            Some(blob_id) => {
                match self
                    .remote_clients
                    .download_archive(remote_config, &blob_id, self.dir(), cancel_token)
                    .await
                {
                    Ok(archive_name) => Some(archive_name),
                    Err(err) => return Ok(Err(err.into_miss())),
                }
            }
            None => None,
        };
        // Now that the archive is here, `-vv` lists its files, as for a local
        // hit. If the run is cancelled meanwhile, it isn't reported.
        let baseline = match (hit.baseline, &output_archive) {
            (Some(details), Some(archive)) => {
                let archive_path = self.dir().join(archive.as_str());
                let outputs = self
                    .run_off_thread(cancel_token, move || list_outputs(&archive_path))
                    .await
                    .flatten();
                Some(Arc::new(BaselineDetails { outputs, ..BaselineDetails::clone(&details) }))
            }
            (baseline, _) => baseline,
        };
        let value = CacheEntryValue { output_archive, ..hit.value };
        Ok(CacheHit { value, baseline, ..hit }.open_archive(self.dir()))
    }

    /// Record an entry locally.
    ///
    /// If a previous entry exists for the same cache key with a different
    /// `output_archive`, the stale archive file is removed (best-effort) so it
    /// doesn't accumulate on disk.
    async fn record(
        &self,
        cache_key: &ExecutionConfig,
        execution_cache_key: &ExecutionCacheKey,
        cache_value: &CacheEntryValue,
    ) -> anyhow::Result<()> {
        // If a previous entry exists with a stale output archive, delete the
        // old file so the cache directory doesn't accumulate orphaned archives.
        if let Some(old_value) = self.get_by_cache_key(cache_key).await?
            && let Some(old_archive) = old_value.output_archive
            && cache_value.output_archive.as_ref() != Some(&old_archive)
        {
            let old_archive_path = self.dir().join(old_archive.as_str());
            // Best-effort cleanup: a missing file (e.g. after a crash or manual
            // cache clear) is fine, so we ignore the error.
            let _ = std::fs::remove_file(old_archive_path.as_path());
        }

        self.upsert_cache_entry(cache_key, cache_value).await?;
        self.upsert_task_fingerprint(execution_cache_key, cache_key).await?;
        Ok(())
    }

    /// Archive the output files and folders of a run, and return the archive's
    /// file name, or `None` if the run has no outputs.
    fn archive_outputs(
        &self,
        workspace_root: &AbsolutePath,
        files: &[RelativePathBuf],
        folders: &[RelativePathBuf],
    ) -> anyhow::Result<Option<Str>> {
        if files.is_empty() && folders.is_empty() {
            return Ok(None);
        }
        let archive_name = vt_str::format!("{}.tar.zst", uuid::Uuid::new_v4());
        let archive_path = self.dir().join(archive_name.as_str());

        let start = Instant::now();
        archive::create_output_archive(workspace_root, files, folders, &archive_path)?;
        tracing::debug!(
            files = files.len(),
            folders = folders.len(),
            bytes = archive::file_size(&archive_path),
            elapsed = ?start.elapsed(),
            "archived the outputs"
        );
        Ok(Some(archive_name))
    }

    /// Update cache after successful execution: archive the outputs of `run`
    /// from `workspace_root`, and record the entry locally as
    /// [`Self::record`] does.
    ///
    /// In `read-write` remote mode, the entry is then uploaded to the remote
    /// cache in the background, and the task doesn't wait for it. Returns
    /// where the upload's error is set if it fails: right away if the upload
    /// can't start, or later by the background upload. Read it after
    /// [`Self::wait_for_uploads`] returns.
    #[tracing::instrument(level = "debug", skip_all)]
    pub async fn update(
        &self,
        cache_metadata: &CacheMetadata,
        run: FinishedRun,
        workspace_root: &AbsolutePath,
    ) -> anyhow::Result<Arc<OnceLock<UploadError>>> {
        let output_archive =
            self.archive_outputs(workspace_root, &run.output_files, &run.output_folders)?;
        let cache_value = CacheEntryValue {
            post_run_fingerprint: run.post_run_fingerprint,
            std_outputs: run.std_outputs.into(),
            duration: run.duration,
            globbed_inputs: run.globbed_inputs,
            output_archive,
        };
        let execution_cache_key = &cache_metadata.execution_cache_key;

        let execution_config = ExecutionConfig::from_metadata(cache_metadata);

        let start = Instant::now();
        self.record(&execution_config, execution_cache_key, &cache_value).await?;
        tracing::debug!(elapsed = ?start.elapsed(), "recorded the cache entry locally");

        let upload_error = Arc::new(OnceLock::new());
        let remote_config = match &cache_metadata.remote_cache {
            Some(
                remote_config @ ResolvedRemoteCacheConfig {
                    access: RemoteCacheAccess::ReadWrite,
                    ..
                },
            ) => remote_config,
            Some(ResolvedRemoteCacheConfig { access: RemoteCacheAccess::Read, .. }) | None => {
                return Ok(upload_error);
            }
        };
        match self.remote_clients.prepare_upload(
            remote_config,
            &execution_config,
            execution_cache_key,
            &cache_value,
            self.dir(),
        ) {
            Ok(upload) => self.uploads.spawn(upload, Arc::clone(&upload_error)),
            Err(err) => {
                tracing::debug!(?err, "remote cache upload failed");
                let _ = upload_error.set(err);
            }
        }
        Ok(upload_error)
    }

    /// The number of uploads to the remote cache still running.
    pub fn pending_uploads(&self) -> usize {
        self.uploads.pending()
    }

    /// Wait for the uploads to the remote cache to finish. If
    /// `interrupt_token` is cancelled first, or already was, the uploads are
    /// cancelled instead, each with [`UploadError::Interrupted`] as its error.
    /// The entries stay in the local cache.
    pub async fn wait_for_uploads(&self, interrupt_token: &CancellationToken) {
        self.uploads.wait(interrupt_token).await;
    }

    /// Restore the output files of `hit` into `workspace_root`.
    ///
    /// A remote hit is recorded locally once its outputs are restored. If
    /// they can't be, its downloaded archive is removed instead, so the next
    /// run fetches it again. Returns an error if the outputs can't be
    /// restored.
    pub async fn restore(
        &self,
        cache_metadata: &CacheMetadata,
        hit: &mut CacheHit,
        workspace_root: &AbsolutePath,
    ) -> anyhow::Result<()> {
        let start = Instant::now();
        if let (Some(archive), Some(name)) = (hit.archive.take(), &hit.value.output_archive) {
            let bytes = archive.metadata().ok().map(|metadata| metadata.len());
            if let Err(err) = archive::extract_output_archive(workspace_root, archive) {
                if hit.source == CacheHitSource::Remote {
                    // Best-effort: the file may already be missing.
                    let _ = std::fs::remove_file(self.dir().join(name.as_str()));
                }
                return Err(err.context("failed to extract the output archive"));
            }
            tracing::debug!(bytes, elapsed = ?start.elapsed(), "extracted the output archive");
        }

        if hit.source == CacheHitSource::Remote {
            let execution_config = ExecutionConfig::from_metadata(cache_metadata);
            if let Err(err) = self
                .record(&execution_config, &cache_metadata.execution_cache_key, &hit.value)
                .await
            {
                // The outputs are restored, so the task still succeeds. The
                // next run fetches the entry from the remote cache again.
                tracing::warn!(?err, "failed to record a remote cache hit locally");
            }
        }
        tracing::debug!(source = ?hit.source, elapsed = ?start.elapsed(), "restored the outputs");
        Ok(())
    }
}

// Basic database operations
impl ExecutionCache {
    async fn get_key_by_value<
        K: SchemaWrite<TaskCacheConfig, Src = K>,
        V: SchemaReadOwned<TaskCacheConfig, Dst = V>,
    >(
        &self,
        table: &str,
        key: &K,
    ) -> anyhow::Result<Option<V>> {
        let Some(value_blob) = self.get_value_blob(table, key).await? else {
            return Ok(None);
        };
        Ok(decode_stored(&value_blob))
    }

    /// The encoded value stored under `key` in `table`.
    #[expect(
        clippy::significant_drop_tightening,
        reason = "lock guard cannot be dropped earlier because prepared statement borrows connection"
    )]
    async fn get_value_blob<K: SchemaWrite<TaskCacheConfig, Src = K>>(
        &self,
        table: &str,
        key: &K,
    ) -> anyhow::Result<Option<Vec<u8>>> {
        let key_blob = serialize_cache(key)?;
        let conn = self.local.conn()?.lock().await;
        #[expect(
            clippy::disallowed_macros,
            reason = "SQL query string for rusqlite requires String"
        )]
        let mut select_stmt =
            conn.prepare_cached(&format!("SELECT value FROM {table} WHERE key=?"))?;
        Ok(select_stmt.query_row::<Vec<u8>, _, _>([key_blob], |row| row.get(0)).optional()?)
    }

    async fn get_by_cache_key(
        &self,
        cache_key: &ExecutionConfig,
    ) -> anyhow::Result<Option<CacheEntryValue>> {
        self.get_key_by_value("cache_entries", cache_key).await
    }

    /// The entry under `cache_key`, still encoded, so that it can be decoded
    /// off the scheduler's thread.
    async fn get_cache_entry_blob(
        &self,
        cache_key: &ExecutionConfig,
    ) -> anyhow::Result<Option<Vec<u8>>> {
        self.get_value_blob("cache_entries", cache_key).await
    }

    async fn get_cache_key_by_execution_key(
        &self,
        execution_cache_key: &ExecutionCacheKey,
    ) -> anyhow::Result<Option<ExecutionConfig>> {
        self.get_key_by_value("task_fingerprints", execution_cache_key).await
    }

    #[expect(
        clippy::significant_drop_tightening,
        reason = "lock guard must be held while executing the prepared statement"
    )]
    async fn upsert<
        K: SchemaWrite<TaskCacheConfig, Src = K>,
        V: SchemaWrite<TaskCacheConfig, Src = V>,
    >(
        &self,
        table: &str,
        key: &K,
        value: &V,
    ) -> anyhow::Result<()> {
        let key_blob = serialize_cache(key)?;
        let value_blob = serialize_cache(value)?;
        let conn = self.local.conn()?.lock().await;
        #[expect(clippy::disallowed_macros, reason = "SQL query string for rusqlite requires String")]
        let mut update_stmt = conn.prepare_cached(&format!(
            "INSERT INTO {table} (key, value) VALUES (?1, ?2) ON CONFLICT(key) DO UPDATE SET value=?2"
        ))?;
        update_stmt.execute([key_blob, value_blob])?;
        Ok(())
    }

    async fn upsert_cache_entry(
        &self,
        cache_key: &ExecutionConfig,
        cache_value: &CacheEntryValue,
    ) -> anyhow::Result<()> {
        self.upsert("cache_entries", cache_key, cache_value).await
    }

    async fn upsert_task_fingerprint(
        &self,
        execution_cache_key: &ExecutionCacheKey,
        cache_entry_key: &ExecutionConfig,
    ) -> anyhow::Result<()> {
        self.upsert("task_fingerprints", execution_cache_key, cache_entry_key).await
    }
}

#[cfg(test)]
mod tests {
    use std::{
        cell::RefCell,
        pin::pin,
        sync::atomic::{AtomicUsize, Ordering},
    };

    use tempfile::TempDir;
    use vt_path::AbsolutePathBuf;

    use super::{remote::tests::execution_config, *};

    /// Results of off-thread work are taken in the order the work finished,
    /// even when the scheduler polls the later task first, as it does when
    /// that task is in a graph nested in another task.
    #[test]
    fn off_thread_results_are_taken_in_the_order_the_work_finished() {
        struct CountWakes(AtomicUsize);
        impl std::task::Wake for CountWakes {
            fn wake(self: Arc<Self>) {
                self.0.fetch_add(1, Ordering::Relaxed);
            }
        }
        let order = Arc::default();
        let token = CancellationToken::new();
        let jobs = RefCell::new(Vec::new());
        let submit = |job| jobs.borrow_mut().push(job);
        let mut first = pin!(run_off_thread(&order, &token, || 1, submit));
        let mut second = pin!(run_off_thread(&order, &token, || 2, submit));
        let wake_count = Arc::new(CountWakes(AtomicUsize::new(0)));
        let waker = Waker::from(Arc::clone(&wake_count));
        let mut cx = Context::from_waker(&waker);

        assert!(first.as_mut().poll(&mut cx).is_pending());
        assert!(second.as_mut().poll(&mut cx).is_pending());
        for job in jobs.take() {
            job();
        }
        let woken = wake_count.0.load(Ordering::Relaxed);
        assert!(second.as_mut().poll(&mut cx).is_pending());
        assert_eq!(first.as_mut().poll(&mut cx), Poll::Ready(Some(1)));
        assert_eq!(wake_count.0.load(Ordering::Relaxed), woken + 1);
        assert_eq!(second.as_mut().poll(&mut cx), Poll::Ready(Some(2)));
    }

    /// Loading the cache creates only its folder. The first use opens the
    /// database, even if the folder was deleted in the meantime.
    #[test]
    fn database_is_opened_on_first_use() {
        let tmp = TempDir::new().unwrap();
        let dir = AbsolutePathBuf::new(tmp.path().join("cache")).unwrap();

        let cache = ExecutionCache::load_from_path(&dir).unwrap();
        assert_eq!(std::fs::read_dir(&dir).unwrap().count(), 0);

        std::fs::remove_dir(&dir).unwrap();
        cache.local.conn().unwrap();
        assert!(dir.join("cache.db").as_path().exists());
    }

    /// A hit restores its outputs even if its entry and archive are deleted
    /// after the lookup. Once the archive is gone, or the entry doesn't decode,
    /// the entry counts as not there, also when a new one is stored.
    #[tokio::test]
    async fn only_usable_entries_are_hits() {
        let tmp = TempDir::new().unwrap();
        let root = Arc::<AbsolutePath>::from(AbsolutePath::new(tmp.path()).unwrap());
        let cache = ExecutionCache::load_from_path(&root.join("cache")).unwrap();
        let config = execution_config(ResolvedGlobConfig::default_auto());
        let metadata = CacheMetadata {
            spawn_fingerprint: config.spawn_fingerprint,
            execution_cache_key: ExecutionCacheKey::ExecAPI(Arc::from([])),
            input_config: config.input_config,
            output_config: config.output_config,
            remote_cache: None,
            unfiltered_envs: Arc::default(),
        };
        let output = RelativePathBuf::new("output.txt").unwrap();
        let store = async || {
            std::fs::write(root.join(&output), "built").unwrap();
            let run = FinishedRun {
                post_run_fingerprint: PostRunFingerprint::default(),
                std_outputs: Vec::new(),
                duration: Duration::ZERO,
                globbed_inputs: BTreeMap::new(),
                output_files: vec![output.clone()],
                output_folders: Vec::new(),
            };
            cache.update(&metadata, run, &root).await.unwrap();
        };
        let look_up = async |run_kind| {
            let (inputs, token) = (Arc::default(), CancellationToken::new());
            cache
                .try_hit(&metadata, &inputs, &root, run_kind, FileCheck::First, &token)
                .await
                .unwrap()
                .unwrap()
        };
        let execute =
            async |sql| cache.local.conn().unwrap().lock().await.execute(sql, ()).unwrap();

        store().await;
        let mut hit = look_up(RunKind::Real).await.unwrap();
        let archive = hit.value.output_archive.as_ref().unwrap();
        std::fs::remove_file(cache.dir().join(archive.as_str())).unwrap();
        for run_kind in [RunKind::Dry, RunKind::Real] {
            let miss = look_up(run_kind).await.unwrap_err();
            assert!(matches!(miss, CacheMiss::NotFound), "{miss:?}");
        }
        execute("DELETE FROM cache_entries").await;
        std::fs::remove_file(root.join(&output)).unwrap();
        cache.restore(&metadata, &mut hit, &root).await.unwrap();
        assert_eq!(std::fs::read_to_string(root.join(&output)).unwrap(), "built");

        store().await;
        execute("UPDATE cache_entries SET value = X'FF'").await;
        execute("UPDATE task_fingerprints SET value = X'FF'").await;
        let miss = look_up(RunKind::Real).await.unwrap_err();
        assert!(matches!(miss, CacheMiss::NotFound), "{miss:?}");
        store().await;
        assert!(look_up(RunKind::Real).await.is_ok());
    }

    fn tracked_env_changed(name: &str) -> Change {
        Change::Env {
            mismatch: EnvMismatch::Changed { name: Str::from(name) },
            source: EnvSource::Tracked,
        }
    }

    /// Env names compare by the platform's rules: on Windows, a tool's
    /// `getEnv('probe_env')` and a query that matches `PROBE_ENV` name the
    /// same env, so its change is listed once.
    #[test]
    fn env_changes_dedupe_by_platform_rules() {
        let comparison = Comparison::new(
            vec![
                tracked_env_changed("probe_env"),
                tracked_env_changed("PROBE_ENV"),
                tracked_env_changed("probe_env"),
            ],
            None,
            false,
        );
        assert_eq!(comparison.changes.len(), if cfg!(windows) { 1 } else { 2 });
    }
}
