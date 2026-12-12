//! Execution cache for storing and retrieving cached command results.

pub mod archive;
pub mod display;
pub mod git;
pub mod location;
pub mod model;
pub mod owned;
pub mod remote;
mod remote_lookup;
pub mod scope;
mod store;
mod validation;

use std::{
    collections::{BTreeMap, BTreeSet},
    ffi::OsStr,
    fmt::Display,
    future, mem,
    panic::{self, AssertUnwindSafe},
    sync::{
        Arc, Mutex as StdMutex, OnceLock, PoisonError,
        atomic::{AtomicBool, Ordering},
    },
    task::{Context, Poll, Waker},
    time::{Duration, Instant},
};

// Re-export display functions for convenience
pub use display::{format_cache_status_inline, format_change};
use rustc_hash::FxHashMap;
use serde::{Deserialize, Serialize};
use tokio::sync::oneshot;
use tokio_util::sync::CancellationToken;
use vt_casefold::EnvName;
use vt_glob::path::PathGlobSet;
use vt_graph::config::{CacheSharingConfig, ResolvedGlobConfig};
use vt_path::{AbsolutePath, AbsolutePathBuf, RelativePathBuf};
use vt_plan::{
    cache_metadata::{CacheMetadata, SpawnFingerprint},
    remote_cache::{RemoteCacheAccess, RemoteCacheAuth, ResolvedRemoteCacheConfig},
};
use vt_remote_cache::TlsConfig;
use vt_str::Str;
use wincode::{
    SchemaRead, SchemaReadOwned, SchemaWrite,
    config::Configuration,
    error::{ReadResult, WriteResult},
};

pub use self::remote::NO_BACKOFF_ENV as REMOTE_CACHE_NO_BACKOFF_ENV;
use self::{
    git::GitRepository,
    location::Project,
    model::{Digest, Origin},
    owned::{OutputFilter, OwnedOutputs, RunWrites},
    remote::{ManifestTask, ReadError, RemoteClients, RemoteUploads, UploadError},
    remote_lookup::{Endorsement, LateReasons, RemoteView, RunManifests},
    scope::{RunScope, Stores},
    store::{Candidate, LastRun, Limits, LocalStore, Record, StoredResult, Used},
};
use super::{
    event::RunKind,
    execute::{
        fingerprint::{PathFingerprint, PostRunFingerprint},
        ignored_paths::relative_cache_root,
        pipe::StdOutput,
        selector::{Observer, Selector},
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

/// An execution's config: the fields of its weak fingerprint.
///
/// A lookup hashes the key into the weak fingerprint, which finds the
/// selectors earlier runs recorded. With the files matching the input globs
/// it gives the pre-run fingerprint, which every result's key derives from.
/// The store also keeps the key of each worktree's last run of a task whole,
/// so a miss can say which field changed.
#[derive(Debug, SchemaWrite, SchemaRead, Serialize, PartialEq, Eq, Clone)]
pub struct CacheEntryKey {
    /// The spawn fingerprint (command, args, cwd, envs)
    pub spawn_fingerprint: SpawnFingerprint,
    /// Resolved input configuration that affects cache behavior.
    /// Glob patterns are workspace-root-relative.
    pub input_config: ResolvedGlobConfig,
    /// Resolved output configuration that affects cache restoration.
    /// Glob patterns are workspace-root-relative.
    pub output_config: ResolvedGlobConfig,
}

impl CacheEntryKey {
    fn from_metadata(cache_metadata: &CacheMetadata) -> Self {
        Self {
            spawn_fingerprint: cache_metadata.spawn_fingerprint.clone(),
            input_config: cache_metadata.input_config.clone(),
            output_config: cache_metadata.output_config.clone(),
        }
    }
}

/// The result of one run of a task, stored under the strong fingerprint of
/// the state it ran in.
///
/// Contains the post-run fingerprint (from fspy), captured outputs,
/// execution duration, and explicit input file hashes. The fingerprint holds
/// what the run observed, so a miss can name the file that changed, and the
/// result's checks, which a lookup runs once it has the result (see
/// [`Self::check`]): the envs the task's tools asked for, and the paths the
/// task wrote and then read.
#[derive(Debug, SchemaWrite, SchemaRead, Serialize)]
pub struct CacheEntryValue {
    pub post_run_fingerprint: PostRunFingerprint,
    pub std_outputs: Arc<[StdOutput]>,
    pub duration: Duration,
    /// Hashes of explicit input files computed from positive globs.
    /// Files matching negative globs are already filtered out.
    /// Path is relative to workspace root, value is `xxHash3_64` of file content.
    ///
    /// The pre-run fingerprint covers them, so a result found under its key
    /// came from a run that matched the same files. The local store keeps
    /// the list so that a miss can name the file that changed. A result in
    /// the remote cache goes without it (see `remote::RemoteValue`): it
    /// would cost every reader a few bytes per matched file, read by the task
    /// or not. A remote hit fills it in from the workspace.
    pub globbed_inputs: BTreeMap<RelativePathBuf, u64>,
    /// The output archive, relative to the store's folder: the name its
    /// result's key gives it (see [`model::archive_name`]). `None` if no
    /// output files were produced.
    pub output_archive: Option<Str>,
    /// Who produced the result.
    pub origin: Origin,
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
}

/// A cache hit: the entry to replay, and the cache it came from.
#[derive(Debug)]
pub struct CacheHit {
    pub value: CacheEntryValue,
    pub source: CacheHitSource,
    /// With `vp run -vv`, what the entry depends on and its outputs.
    pub baseline: Option<Arc<BaselineDetails>>,
    /// The records the hit used.
    pub(crate) located: Located,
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

/// A lookup that found no result to use.
#[derive(Debug)]
pub struct Missed {
    /// Why, as far as the lookup knows when it ends.
    pub miss: CacheMiss,
    /// Set when `miss` has no entry to compare with and the remote cache's
    /// run manifests may still name one: the task starts while they are
    /// read.
    pub late_reason: Option<LateMissReason>,
}

impl From<CacheMiss> for Missed {
    fn from(miss: CacheMiss) -> Self {
        Self { miss, late_reason: None }
    }
}

/// Where the reason of a miss arrives when its task started without it.
///
/// The reason is read from the run manifests of the remote cache in the
/// background. It is final once
/// [`ExecutionCache::wait_for_late_miss_reasons`] returns: still unset then,
/// the miss has no entry to compare with.
#[derive(Debug, Clone, Default)]
pub struct LateMissReason(Arc<OnceLock<CacheMiss>>);

impl LateMissReason {
    /// The reason, once it has arrived.
    pub fn get(&self) -> Option<&CacheMiss> {
        self.0.get()
    }

    /// Set the reason. The first one stays.
    pub fn set(&self, reason: CacheMiss) {
        let _ = self.0.set(reason);
    }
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
    /// changed: then only the key of the task's previous cached run is
    /// compared, not the run itself.
    pub baseline_duration: Option<Duration>,
    /// Other files may have changed too: the file check stopped at the first
    /// changed file or couldn't check some of them, or, after a command,
    /// config or env change, didn't run.
    pub changes_partial: bool,
    /// With `vp run -vv`, what the cached run depends on and its outputs.
    /// `None` after a command, config or env change, when only the previous
    /// run's key is compared.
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

    /// The miss for a cached run, `value`, that differs from the execution
    /// as `checked` found.
    fn of_value(value: &CacheEntryValue, checked: Checked) -> Self {
        Self::new(checked.changes, Some(value.duration), checked.partial)
    }

    /// The miss for a task whose previous cached run is stored under
    /// `old_key`: only the keys are compared, so the files and tracked envs
    /// aren't checked.
    fn of_key(old_key: &CacheEntryKey, current_key: &CacheEntryKey) -> Self {
        Self::new(old_key.changes_to(current_key), None, true)
    }

    /// The miss for a task whose previous cached run has the same key and
    /// another pre-run fingerprint: the files matching its input globs
    /// changed. Which ones isn't known, and nothing else is compared.
    fn of_input_files() -> Self {
        Self::new(vec![Change::InputFiles], None, true)
    }

    /// The comparison, with `baseline` describing the cached run.
    fn with_baseline(self, baseline: Option<Arc<BaselineDetails>>) -> Self {
        Self { baseline, ..self }
    }
}

/// What comparing a cached run with the execution found.
#[derive(Debug)]
pub struct Checked {
    /// Every difference found. Empty when the cached run matches.
    pub changes: Vec<Change>,
    /// Some files weren't checked, as in [`Comparison::changes_partial`].
    pub partial: bool,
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
    /// The files matching the task's input globs changed: one was added,
    /// removed or modified. The cached run comes from another machine, whose
    /// run manifest holds a digest of those files without their names.
    InputFiles,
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
            Self::InputFiles => (7, exact(""), 0),
            Self::File { kind, path } => {
                let how = match kind {
                    InputChangeKind::ContentModified => 0,
                    InputChangeKind::Added => 1,
                    InputChangeKind::Removed => 2,
                };
                (8, exact(path.as_str()), how)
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

/// On-disk schema version of the cache: the layout of the local store, the
/// encoding of its records, and what a fingerprint covers.
///
/// Bump this whenever any of them changes in an incompatible way.
///
/// The version names the local store's folder (see
/// [`cache_schema_dir_name`], e.g. `v27`) and is hashed into every record's
/// key (see [`model`]). Vite+ builds that pin different versions never open
/// each other's database and share no remote entries: each keeps its own
/// cache warm across branch switches, and a cache from a different version is
/// ignored rather than aborting the run. Bumping the version starts a fresh
/// cache.
const CACHE_SCHEMA_VERSION: u32 = 27;

/// Name of the per-version subdirectory (e.g. `v27`) under the task-cache
/// directory that holds the database and output archives for the current
/// [`CACHE_SCHEMA_VERSION`].
pub fn cache_schema_dir_name() -> Str {
    vt_str::format!("v{CACHE_SCHEMA_VERSION}")
}

/// How many selectors a lookup tries in each store, and how many results it
/// reads under one strong fingerprint in the local store. It's also how many
/// entries a key keeps on the reference server.
const MAX_CANDIDATES: usize = 8;

/// Move the finished archive at `from` to its place in the store, `to`.
///
/// An archive is named after the result it belongs to, so one already at
/// `to` holds the same outputs. Another run that holds it open stops the
/// rename on Windows, and that archive then serves this result too.
///
/// # Errors
///
/// Returns the rename's error when no archive is at `to` afterwards.
pub(super) fn place_archive(from: &AbsolutePath, to: &AbsolutePath) -> std::io::Result<()> {
    let Err(err) = std::fs::rename(from.as_path(), to.as_path()) else {
        return Ok(());
    };
    let _ = std::fs::remove_file(from.as_path());
    if to.as_path().exists() { Ok(()) } else { Err(err) }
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
    // The wait borrows the order and the ticket, and leaves the result alone:
    // a future that waits for its turn can then move to another thread
    // whatever the result holds.
    let (order, ticket) = (&finished.order, finished.ticket);
    cancel_token.run_until_cancelled(future::poll_fn(|cx| order.take_turn(ticket, cx))).await?;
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

    /// Ready once the turn of the result with `ticket` has come, which ends
    /// it.
    fn take_turn(&self, ticket: u64, cx: &Context<'_>) -> Poll<()> {
        let mut state = self.lock();
        if state.next == ticket {
            Self::end_turn(state);
            return Poll::Ready(());
        }
        state.waiting.push(cx.waker().clone());
        drop(state);
        Poll::Pending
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

/// What a lookup validates results against: the execution's current envs and
/// explicit inputs, and the files under the workspace root. It owns all of
/// them, so that results can be checked off the scheduler's thread.
#[derive(Clone)]
struct Validation {
    /// The execution's `CacheMetadata::unfiltered_envs`.
    unfiltered_envs: Arc<FxHashMap<EnvName<Arc<OsStr>>, Arc<OsStr>>>,
    globbed_inputs: Arc<BTreeMap<RelativePathBuf, u64>>,
    input_negative_globs: Arc<PathGlobSet<'static>>,
    workspace_root: Arc<AbsolutePath>,
    /// Workspace-relative task cache root, left out of directory listings.
    cache_root: Option<RelativePathBuf>,
    /// How many changed files to look for.
    file_check: FileCheck,
}

impl Validation {
    /// Validate `cache_value` as [`CacheEntryValue::validate`] does.
    fn validate(&self, cache_value: &CacheEntryValue) -> anyhow::Result<Checked> {
        cache_value.validate(
            &self.unfiltered_envs,
            &self.globbed_inputs,
            &self.input_negative_globs,
            &self.workspace_root,
            self.cache_root.as_deref(),
            self.file_check,
        )
    }

    /// Run the checks of `cache_value`, as [`CacheEntryValue::check`] does.
    fn check(&self, cache_value: &CacheEntryValue) -> anyhow::Result<Checked> {
        cache_value.check(
            &self.unfiltered_envs,
            &self.input_negative_globs,
            &self.workspace_root,
            self.cache_root.as_deref(),
            self.file_check,
        )
    }
}

/// One lookup of a task: what identifies the execution, and what its
/// candidate selectors are observed in. Both phases share it, each off the
/// scheduler's thread.
struct Lookup {
    key: CacheEntryKey,
    /// `key`, encoded.
    key_bytes: Vec<u8>,
    weak: Digest,
    /// The weak fingerprint with the files matching the input globs.
    pre_run: Digest,
    /// The encoded task identity.
    task: Vec<u8>,
    scope: Arc<RunScope>,
    validation: Validation,
    observer: Observer,
    /// Whether the task's inputs are inferred. When they aren't, the task
    /// has one selector, the empty one, and no index is read for it.
    includes_auto: bool,
    run_kind: RunKind,
}

impl Lookup {
    /// The strong fingerprint that the selector `digest` gives in the current
    /// workspace.
    fn strong(&self, digest: &Digest, selector: &Selector) -> anyhow::Result<Digest> {
        let observations = self.observer.observe(selector)?;
        Ok(model::strong_fingerprint(&self.pre_run, digest, &observations)?)
    }

    /// The selectors to try in the local store, at most [`MAX_CANDIDATES`]:
    /// those its index lists for the weak fingerprint, the one of `worktree`'s
    /// last run first. A task without inference has one, the empty selector,
    /// and the index isn't read for it.
    fn local_candidates(
        &self,
        store: &LocalStore,
        worktree: &str,
    ) -> anyhow::Result<Vec<Candidate>> {
        if self.includes_auto {
            return store.candidates(&self.weak, worktree, &self.task, MAX_CANDIDATES);
        }
        let selector = Selector::default();
        Ok(vec![Candidate {
            digest: model::selector_digest(&selector)?,
            selector: remote::compress_record(&selector)?,
        }])
    }
}

/// A selector whose strong fingerprint a lookup computed.
#[derive(Debug, Clone)]
struct Computed {
    digest: Digest,
    /// The compressed selector.
    selector: Arc<[u8]>,
    strong: Digest,
}

/// The records a hit used: the store names them as the worktree's last run
/// of the task. A remote hit also carries what recording it locally needs.
#[derive(Debug)]
pub struct Located {
    used: Used,
    /// The pre-run fingerprint of the execution that hit.
    pre_run: Digest,
    /// The compressed selector.
    selector: Arc<[u8]>,
    /// What the lookup read of the remote index, for a remote hit.
    view: Option<Arc<RemoteView>>,
    /// A remote hit's entry as fetched, if the run stores it again in its
    /// own partition.
    endorsement: Option<Endorsement>,
}

/// Where a store keeps its records, and whose they are.
pub struct CacheOptions {
    /// The folder that holds the database and the output archives.
    pub dir: AbsolutePathBuf,
    /// The workspace root, which names this worktree in the store.
    pub workspace_root: Arc<AbsolutePath>,
    /// The session's environment, which names a CI job's branch and event.
    pub envs: Arc<FxHashMap<EnvName<Arc<OsStr>>, Arc<OsStr>>>,
    /// The repository that holds the workspace, if one does.
    pub repository: Option<GitRepository>,
    /// The project's directory, when the store is in a cache directory.
    pub project: Option<Project>,
    /// Skip backoff between remote cache retries.
    pub no_backoff: bool,
}

#[derive(Debug)]
pub struct ExecutionCache {
    store: Arc<LocalStore>,
    /// This worktree's name in the store: its workspace root's canonical
    /// path.
    worktree: Str,
    /// The folder of a store that goes when the run ends: a run that can't
    /// write its store keeps its records there.
    ephemeral: Option<tempfile::TempDir>,
    envs: Arc<FxHashMap<EnvName<Arc<OsStr>>, Arc<OsStr>>>,
    repository: Option<GitRepository>,
    project: Option<Project>,
    /// The lineages and trust class of this run.
    scope: StdMutex<Arc<RunScope>>,
    remote_clients: RemoteClients,
    uploads: RemoteUploads,
    finish_order: Arc<FinishOrder>,
    /// The records this run's hits used. Their last-use times are written in
    /// one transaction when the run ends.
    used: StdMutex<Vec<Used>>,
    /// What this run's lookups read of the remote index, by weak
    /// fingerprint, until the task's result is stored.
    views: StdMutex<FxHashMap<Digest, Arc<RemoteView>>>,
    /// What this run's manifests will list, per remote cache, and the
    /// manifests it fetched.
    manifests: Arc<RunManifests>,
    /// The miss reasons still being looked up when their tasks started.
    late_reasons: LateReasons,
    /// See [`Self::wrote_remote_without_branch`].
    wrote_without_branch: AtomicBool,
}

impl ExecutionCache {
    /// Open the store in `path` for a workspace at the same path. For tests.
    pub fn load_from_path(path: &AbsolutePath) -> anyhow::Result<Self> {
        Self::open(
            CacheOptions {
                dir: path.to_absolute_path_buf(),
                workspace_root: Arc::from(path),
                envs: Arc::default(),
                repository: None,
                project: None,
                no_backoff: false,
            },
            TlsConfig::default,
        )
    }

    /// Open a store in a new temporary folder, which is removed when the
    /// cache is dropped: for a run that can't write the store `options`
    /// names. The run still restores from the remote cache and stores to it.
    pub fn open_ephemeral(
        options: CacheOptions,
        tls: impl FnOnce() -> TlsConfig + Send + 'static,
    ) -> anyhow::Result<Self> {
        let folder = tempfile::Builder::new().prefix("vp-task-cache-").tempdir()?;
        let dir = AbsolutePathBuf::new(folder.path().to_path_buf())
            .ok_or_else(|| anyhow::anyhow!("the temporary folder's path isn't absolute"))?;
        let mut cache = Self::open(CacheOptions { dir, project: None, ..options }, tls)?;
        cache.ephemeral = Some(folder);
        Ok(cache)
    }

    /// Open the store that `options` names. Its remote cache requests verify
    /// certificates as the settings from `tls` configure. `tls` is called
    /// once, when the first remote cache client is created.
    #[tracing::instrument(level = "debug", skip_all)]
    pub fn open(
        options: CacheOptions,
        tls: impl FnOnce() -> TlsConfig + Send + 'static,
    ) -> anyhow::Result<Self> {
        let CacheOptions { dir, workspace_root, envs, repository, project, no_backoff } = options;
        tracing::info!("Opening the task cache at {}", dir.as_path().display());
        let store = LocalStore::open(&dir)?;
        let scope = RunScope::detect(&envs, repository.as_ref(), &CacheSharingConfig::default());
        tracing::debug!(?scope, "resolved the run's lineage and trust class");
        Ok(Self {
            store: Arc::new(store),
            worktree: Str::from(
                location::identity_of(&workspace_root).as_path().to_string_lossy().as_ref(),
            ),
            ephemeral: None,
            envs,
            repository,
            project,
            scope: StdMutex::new(Arc::new(scope)),
            remote_clients: RemoteClients::new(no_backoff, tls),
            uploads: RemoteUploads::default(),
            finish_order: Arc::default(),
            used: StdMutex::default(),
            views: StdMutex::default(),
            manifests: Arc::default(),
            late_reasons: LateReasons::default(),
            wrote_without_branch: AtomicBool::new(false),
        })
    }

    /// The folder that holds the database and the output archives.
    pub fn dir(&self) -> &AbsolutePath {
        self.store.dir()
    }

    /// Whether the store outlives the run.
    pub const fn is_persistent(&self) -> bool {
        self.ephemeral.is_none()
    }

    /// Apply the branch names and trust settings of the workspace's
    /// `cache.sharing` config to the executions that follow. Until then the
    /// run has the names its environment and checkout give it.
    pub fn configure_sharing(&self, config: &CacheSharingConfig) {
        let scope = RunScope::detect(&self.envs, self.repository.as_ref(), config);
        tracing::debug!(?scope, "resolved the run's lineage and trust class");
        *self.scope.lock().unwrap_or_else(PoisonError::into_inner) = Arc::new(scope);
    }

    /// The lineages and trust class of this run.
    fn scope(&self) -> Arc<RunScope> {
        Arc::clone(&self.scope.lock().unwrap_or_else(PoisonError::into_inner))
    }

    /// Try to hit the cache for an execution, in two phases: its weak
    /// fingerprint finds the selectors earlier runs recorded, and each
    /// selector, observed in the workspace, gives the strong fingerprint a
    /// matching result is stored under. A task without inference skips the
    /// first phase: its one selector is the empty one.
    /// Returns `Ok(Some(Ok(cache_hit)))` on cache hit, `Ok(Some(Err(missed)))`
    /// on miss.
    ///
    /// After a local miss, the remote cache is queried if the task has one. A
    /// remote hit has its output archive downloaded into the local store, is
    /// recorded locally by [`Self::restore`], and is never uploaded. If this
    /// worktree has a run of the task to compare with, its miss reason is
    /// kept. Otherwise the reason comes from the remote cache. A real run's
    /// task doesn't wait for that reason: one that isn't ready when the
    /// lookup ends arrives in [`Missed::late_reason`].
    ///
    /// Selectors are observed and results checked on rayon's pool, as
    /// [`Self::run_off_thread`] describes, so other tasks' lookups don't wait for
    /// them. The lookup stops when `cancel_token` is cancelled. A cancelled
    /// remote request or check is a [`ReadError::Cancelled`] miss, and a
    /// cancelled local lookup returns `Ok(None)`. Either way the task
    /// doesn't start, so nothing is reported.
    ///
    /// A dry run (`RunKind::Dry`) writes nothing: a local hit isn't recorded,
    /// and a remote hit's archive isn't downloaded. `file_check` says how many
    /// changed files a miss lists.
    #[tracing::instrument(level = "debug", skip_all)]
    #[expect(clippy::too_many_arguments, reason = "each argument is part of one lookup")]
    pub async fn try_hit(
        &self,
        cache_metadata: &CacheMetadata,
        globbed_inputs: &Arc<BTreeMap<RelativePathBuf, u64>>,
        workspace_root: &Arc<AbsolutePath>,
        cache_dir: &AbsolutePath,
        run_kind: RunKind,
        file_check: FileCheck,
        cancel_token: &CancellationToken,
    ) -> anyhow::Result<Option<Result<CacheHit, Missed>>> {
        let key = CacheEntryKey::from_metadata(cache_metadata);
        let key_bytes = serialize_cache(&key)?;
        // Part of the key, so the same as when a result was recorded.
        let input_negative_globs =
            Arc::new(PathGlobSet::new(&cache_metadata.input_config.negative_globs)?.into_owned());
        let cache_root = relative_cache_root(cache_dir, workspace_root);
        let weak = model::weak_fingerprint(&key_bytes);
        let lookup = Arc::new(Lookup {
            weak,
            pre_run: model::pre_run_fingerprint(&weak, globbed_inputs)?,
            key,
            key_bytes,
            task: serialize_cache(&cache_metadata.execution_cache_key)?,
            scope: self.scope(),
            validation: Validation {
                unfiltered_envs: Arc::clone(&cache_metadata.unfiltered_envs),
                globbed_inputs: Arc::clone(globbed_inputs),
                input_negative_globs: Arc::clone(&input_negative_globs),
                workspace_root: Arc::clone(workspace_root),
                cache_root: cache_root.clone(),
                file_check,
            },
            observer: Observer::new(input_negative_globs, Arc::clone(workspace_root), cache_root),
            includes_auto: cache_metadata.input_config.includes_auto,
            run_kind,
        });

        let start = Instant::now();
        let (store, worktree, shared) =
            (Arc::clone(&self.store), self.worktree.clone(), Arc::clone(&lookup));
        let Some(local) = self
            .run_off_thread(cancel_token, move || lookup_local(&store, &worktree, &shared))
            .await
        else {
            return Ok(None);
        };
        let LocalLookup { outcome, computed } = local?;
        tracing::debug!(
            outcome = match &outcome {
                Ok(_) => "hit",
                Err(CacheMiss::NotFound) => "not_found",
                Err(_) => "mismatch",
            },
            candidates = computed.len(),
            elapsed = ?start.elapsed(),
            "looked up the local cache"
        );
        let local_miss = match outcome {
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
            None => return Ok(Some(Err(local_miss.into()))),
        };
        let start = Instant::now();
        let remote_lookup = self
            .try_hit_remote(
                remote_config,
                &lookup,
                computed,
                matches!(local_miss, CacheMiss::NotFound),
                cancel_token,
            )
            .await;
        tracing::debug!(
            outcome = match remote_lookup.as_ref().map_err(|missed| &missed.miss) {
                Ok(_) => "hit",
                Err(CacheMiss::NotFound) => "not_found",
                Err(CacheMiss::Changed(_)) => "mismatch",
                Err(CacheMiss::RemoteReadFailed(_)) => "read_failed",
            },
            late_reason = matches!(&remote_lookup, Err(missed) if missed.late_reason.is_some()),
            elapsed = ?start.elapsed(),
            "looked up the remote cache"
        );
        let remote_miss = match remote_lookup {
            Ok(hit) => return Ok(Some(Ok(hit))),
            Err(missed) => missed,
        };
        // The remote lookup explains a miss only when the local one has no
        // entry to compare with, so a late reason belongs to such a miss.
        Ok(Some(Err(match local_miss {
            CacheMiss::NotFound => remote_miss,
            local_miss => local_miss.into(),
        })))
    }

    /// With [`FileCheck::AllAndBaseline`], what `vp run -vv` shows of the
    /// cached run `value`, stored for executions with `key` in the cache
    /// `source`. A local run's outputs are listed from its archive in `dir`,
    /// the local store's folder. A remote run's archive isn't downloaded yet,
    /// so its outputs are [`BaselineOutputs::NotDownloaded`] until a real run
    /// downloads it. It reads the archive, so lookups call it off the
    /// scheduler's thread.
    fn describe(
        file_check: FileCheck,
        key: &CacheEntryKey,
        value: &CacheEntryValue,
        source: CacheHitSource,
        dir: &AbsolutePath,
    ) -> Option<Arc<BaselineDetails>> {
        if file_check != FileCheck::AllAndBaseline {
            return None;
        }
        let fingerprint = &value.post_run_fingerprint;
        // Env names compare by the platform's rules, so on Windows `FOO` in
        // `cache.env` and a tool's `getEnv('foo')` are one name.
        let mut envs: Vec<Str> = key
            .spawn_fingerprint
            .env_fingerprints()
            .fingerprinted_envs
            .keys()
            .chain(fingerprint.tracked_envs.keys())
            .chain(fingerprint.tracked_env_queries.values().flat_map(BTreeMap::keys))
            .cloned()
            .collect();
        envs.sort_by(|a, b| EnvName::new(a.as_str()).cmp(&EnvName::new(b.as_str())));
        envs.dedup_by(|a, b| EnvName::new(a.as_str()) == EnvName::new(b.as_str()));
        let mut inputs: BTreeMap<RelativePathBuf, BaselinePath> = value
            .globbed_inputs
            .iter()
            .map(|(path, hash)| {
                (path.clone(), BaselinePath::File { hash: *hash, may_be_missing: false })
            })
            .collect();
        for (path, input) in &fingerprint.inferred_inputs {
            let recorded = match &input.fingerprint {
                PathFingerprint::FileContentHash(hash) => {
                    BaselinePath::File { hash: *hash, may_be_missing: input.may_be_missing }
                }
                PathFingerprint::Folder(listing) => BaselinePath::Dir {
                    entries: listing
                        .as_ref()
                        .map(|listing| listing.entries.keys().cloned().collect()),
                    may_be_missing: input.may_be_missing,
                },
                PathFingerprint::NotFound => BaselinePath::Missing,
            };
            inputs.insert(path.clone(), recorded);
        }
        let outputs = match (source, &value.output_archive) {
            (_, None) => Some(BaselineOutputs::Listed(Vec::new())),
            (CacheHitSource::Remote, Some(_)) => Some(BaselineOutputs::NotDownloaded),
            (CacheHitSource::Local, Some(archive)) => list_outputs(&dir.join(archive.as_str())),
        };
        Some(Arc::new(BaselineDetails { envs, inputs, outputs }))
    }

    /// Update the cache after a successful execution: record its selector,
    /// an index entry and its result in the local store, and name them as
    /// this worktree's last run of the task. A task without inference
    /// records its result alone. `cache_value.output_archive`
    /// names the archive the run just wrote into `cache_dir`. It takes the
    /// name its result's key gives it before the result is recorded, so a
    /// result in the store always has its archive, and an earlier state's
    /// archive stays.
    ///
    /// A run that writes to the remote cache then uploads the result in the
    /// background, and the task doesn't wait for it. Returns where the
    /// upload's error is set if it fails: right away if the upload can't
    /// start, or later by the background upload. Read it after
    /// [`Self::wait_for_uploads`] returns.
    #[tracing::instrument(level = "debug", skip_all)]
    pub async fn update(
        &self,
        cache_metadata: &CacheMetadata,
        mut cache_value: CacheEntryValue,
        cache_dir: &AbsolutePath,
    ) -> anyhow::Result<Arc<OnceLock<UploadError>>> {
        let start = Instant::now();
        let scope = self.scope();
        let key_bytes = serialize_cache(&CacheEntryKey::from_metadata(cache_metadata))?;
        let weak = model::weak_fingerprint(&key_bytes);
        let pre_run = model::pre_run_fingerprint(&weak, &cache_value.globbed_inputs)?;
        let task = serialize_cache(&cache_metadata.execution_cache_key)?;
        // Without inference the run recorded no paths, so this is the empty
        // selector, which a lookup tries without an index.
        let includes_auto = cache_metadata.input_config.includes_auto;
        let fingerprint = &cache_value.post_run_fingerprint;
        let selector = Selector::of(fingerprint);
        let selector_digest = model::selector_digest(&selector)?;
        let selector_bytes: Arc<[u8]> = remote::compress_record(&selector)?.into();
        let strong = model::recorded_strong_fingerprint(&pre_run, &selector_digest, fingerprint)?;
        let envs = model::envs_digest(fingerprint)?;
        let trust = &scope.produces;
        cache_value.origin = scope.origin();

        if let Some(written) = cache_value.output_archive.take() {
            let name = model::archive_name(trust, &strong, &envs);
            let (from, to) = (cache_dir.join(written.as_str()), cache_dir.join(name.as_str()));
            if let Some(folder) = to.parent() {
                std::fs::create_dir_all(folder.as_path())?;
            }
            place_archive(&from, &to)?;
            cache_value.output_archive = Some(name);
        }

        let value_bytes = serialize_cache(&cache_value)?;
        let used = Used { weak, selector: selector_digest, trust: trust.clone(), strong, envs };
        self.store.record(
            &Record {
                worktree: self.worktree.as_str(),
                task: &task,
                key: &key_bytes,
                weak: &weak,
                selector_digest: &selector_digest,
                selector: includes_auto.then_some(&selector_bytes[..]),
                trust,
                strong: &strong,
                envs: &envs,
                value: &value_bytes,
                archive: cache_value.output_archive.as_deref(),
            },
            store::now(),
        )?;
        tracing::debug!(elapsed = ?start.elapsed(), "recorded the result locally");

        let view = self.views.lock().unwrap_or_else(PoisonError::into_inner).remove(&weak);
        let upload_error = Arc::new(OnceLock::new());
        let Some(remote_config) = self.written_remote(cache_metadata, &scope) else {
            return Ok(upload_error);
        };
        let upload = self.prepare_upload(
            remote_config,
            &scope,
            cache_value,
            &used,
            &selector_bytes,
            view.as_deref(),
            !includes_auto,
            ManifestTask { task, key: key_bytes, pre_run, selector: selector_digest, strong },
        );
        match upload {
            Ok(upload) => self.uploads.spawn(upload, Arc::clone(&upload_error)),
            Err(err) => {
                tracing::debug!(?err, "remote cache upload failed");
                let _ = upload_error.set(err);
            }
        }
        Ok(upload_error)
    }

    /// The remote cache that the run of `scope` writes `cache_metadata`'s
    /// execution to, if it writes to one: the execution has `read-write`
    /// access, and [`writes_remote`] says the run stores there, going by the
    /// protocol version that the answers to the run's fetches stated.
    fn written_remote<'a>(
        &self,
        cache_metadata: &'a CacheMetadata,
        scope: &RunScope,
    ) -> Option<&'a ResolvedRemoteCacheConfig> {
        let remote_config = match &cache_metadata.remote_cache {
            Some(
                remote_config @ ResolvedRemoteCacheConfig {
                    access: RemoteCacheAccess::ReadWrite,
                    ..
                },
            ) => remote_config,
            Some(ResolvedRemoteCacheConfig { access: RemoteCacheAccess::Read, .. }) | None => {
                return None;
            }
        };
        let server_protocol = || {
            self.remote_clients
                .endpoint(remote_config)
                .ok()
                .and_then(|endpoint| endpoint.server_protocol())
        };
        let writes = writes_remote(&remote_config.auth, scope.stores, server_protocol);
        if writes && scope.lineage.is_none() {
            self.wrote_without_branch.store(true, Ordering::Relaxed);
        }
        writes.then_some(remote_config)
    }

    /// Whether the run wrote to a remote cache without knowing its branch:
    /// on a tag, a detached commit, or outside a repository. Its index
    /// entries then sit with those of every other such run.
    pub fn wrote_remote_without_branch(&self) -> bool {
        self.wrote_without_branch.load(Ordering::Relaxed)
    }

    /// The number of uploads to the remote cache still running.
    pub fn pending_uploads(&self) -> usize {
        self.uploads.pending()
    }

    /// The protocol version of the oldest remote cache server that answered
    /// this run, if this client speaks a later one. A server of version 1
    /// keeps no partitions, so pull requests and merge queue runs store
    /// nothing in it.
    pub fn old_remote_server_protocol(&self) -> Option<u32> {
        self.remote_clients.old_server_protocol()
    }

    /// Wait for the uploads to the remote cache to finish. If
    /// `interrupt_token` is cancelled first, or already was, the uploads are
    /// cancelled instead, each with [`UploadError::Interrupted`] as its error.
    /// The entries stay in the local cache.
    ///
    /// The run's manifests are stored once the uploads are done.
    pub async fn wait_for_uploads(&self, interrupt_token: &CancellationToken) {
        self.uploads.wait(interrupt_token).await;
        self.store_manifests(interrupt_token).await;
    }

    /// The files that the task named by `task` put into this worktree (see
    /// [`owned`]): none if they can't be read.
    fn owned_outputs(&self, task: &[u8]) -> OwnedOutputs {
        let stored = self.store.owned_outputs(self.worktree.as_str(), task);
        match stored.and_then(|files| files.as_deref().map(OwnedOutputs::decode).transpose()) {
            Ok(owned) => owned.unwrap_or_default(),
            Err(err) => {
                tracing::warn!(?err, "failed to read the files the task put into the worktree");
                OwnedOutputs::default()
            }
        }
    }

    /// Keep `next` as the files that the task named by `task` put into this
    /// worktree, unless they are `previous`, which the store already holds.
    fn save_owned_outputs(&self, task: &[u8], previous: &OwnedOutputs, next: &OwnedOutputs) {
        if next == previous {
            return;
        }
        let files = if next.is_empty() { Ok(None) } else { next.encode().map(Some) };
        let saved = files.and_then(|files| {
            let worktree = self.worktree.as_str();
            self.store.set_owned_outputs(worktree, task, files.as_deref(), store::now())
        });
        if let Err(err) = saved {
            // A file that isn't recorded stays where it is.
            tracing::warn!(?err, "failed to record the files the task put into the worktree");
        }
    }

    /// Record the files that a finished run of the task put into
    /// `workspace_root` (see [`owned`]), whatever its exit status, so that a
    /// later hit can remove the ones its result doesn't have.
    ///
    /// Returns the files the task owns there now, which the archive of the
    /// run's result takes: `None` if they can't be told.
    pub fn record_owned_outputs(
        &self,
        cache_metadata: &CacheMetadata,
        writes: &RunWrites<'_>,
        workspace_root: &AbsolutePath,
    ) -> Option<OwnedOutputs> {
        let recorded = (|| {
            let task = serialize_cache(&cache_metadata.execution_cache_key)?;
            let filter = OutputFilter::new(&cache_metadata.output_config)?;
            let previous = self.owned_outputs(&task);
            let next = previous.after_run(&filter, writes, workspace_root);
            self.save_owned_outputs(&task, &previous, &next);
            anyhow::Ok(next)
        })();
        recorded
            .inspect_err(|err| {
                tracing::warn!(?err, "failed to record the files the task put into the worktree");
            })
            .ok()
    }

    /// Restore the output files of `hit` into `workspace_root`, which leaves
    /// the task's outputs there as the cached run left them: the files that
    /// the task put there earlier and that `hit` doesn't have are removed
    /// first (see [`owned`]).
    ///
    /// A remote hit is recorded locally once its outputs are restored. If
    /// they can't be, its downloaded archive is removed instead, so the next
    /// run fetches it again. A local hit whose archive is gone by now is
    /// forgotten, so the next run's task runs. Returns an error if the
    /// outputs can't be restored.
    pub fn restore(
        &self,
        cache_metadata: &CacheMetadata,
        hit: &CacheHit,
        workspace_root: &AbsolutePath,
        cache_dir: &AbsolutePath,
    ) -> anyhow::Result<()> {
        let start = Instant::now();
        let task = serialize_cache(&cache_metadata.execution_cache_key)?;
        let archive_path =
            hit.value.output_archive.as_ref().map(|name| cache_dir.join(name.as_str()));
        let unpack_failed = |archive_path: &AbsolutePath, err: anyhow::Error| {
            match hit.source {
                CacheHitSource::Remote => {
                    // Best-effort: the file may already be missing.
                    let _ = std::fs::remove_file(archive_path.as_path());
                }
                CacheHitSource::Local => {
                    // The archive went after the lookup saw it, as when
                    // another worktree's run trims the store. Without
                    // its result, the next run's task runs.
                    if !archive_path.as_path().exists() {
                        let used = &hit.located.used;
                        let _ = self.store.remove_result(&used.trust, &used.strong, &used.envs);
                    }
                }
            }
            err.context("failed to extract the output archive")
        };

        let archive_files = match &archive_path {
            Some(archive_path) => archive::list_output_files(archive_path)
                .map_err(|err| unpack_failed(archive_path, err.into()))?
                .iter()
                .filter_map(|path| RelativePathBuf::new(path.as_str()).ok())
                .collect(),
            None => Vec::new(),
        };
        let owned = self.owned_outputs(&task);
        let value = &hit.value;
        let restoring = owned.begin_restore(
            &OutputFilter::new(&cache_metadata.output_config)?,
            archive_files,
            |path| {
                value.globbed_inputs.contains_key(path)
                    || value.post_run_fingerprint.inferred_inputs.contains_key(path)
            },
            workspace_root,
        )?;
        if let Some(archive_path) = &archive_path {
            archive::extract_output_archive(workspace_root, archive_path)
                .map_err(|err| unpack_failed(archive_path, err))?;
            tracing::debug!(
                bytes = archive::file_size(archive_path),
                elapsed = ?start.elapsed(),
                "extracted the output archive"
            );
        }
        self.save_owned_outputs(&task, &owned, &restoring.finish(workspace_root));

        let Located { used, pre_run, selector, .. } = &hit.located;
        self.used.lock().unwrap_or_else(PoisonError::into_inner).push(used.clone());
        let key_bytes = serialize_cache(&CacheEntryKey::from_metadata(cache_metadata))?;
        let includes_auto = cache_metadata.input_config.includes_auto;
        if hit.source == CacheHitSource::Remote {
            let recorded =
                serialize_cache(&hit.value).map_err(anyhow::Error::from).and_then(|value_bytes| {
                    self.store.record(
                        &Record {
                            worktree: self.worktree.as_str(),
                            task: &task,
                            key: &key_bytes,
                            weak: &used.weak,
                            selector_digest: &used.selector,
                            selector: includes_auto.then_some(&selector[..]),
                            trust: &used.trust,
                            strong: &used.strong,
                            envs: &used.envs,
                            value: &value_bytes,
                            archive: hit.value.output_archive.as_deref(),
                        },
                        store::now(),
                    )
                });
            if let Err(err) = recorded {
                // The outputs are restored, so the task still succeeds. The
                // next run fetches the entry from the remote cache again.
                tracing::warn!(?err, "failed to record a remote cache hit locally");
            }
        }
        let scope = self.scope();
        if let Some(remote_config) = self.written_remote(cache_metadata, &scope) {
            self.after_hit(
                remote_config,
                &scope,
                &hit.located,
                !includes_auto,
                ManifestTask {
                    task,
                    key: key_bytes,
                    pre_run: *pre_run,
                    selector: used.selector,
                    strong: used.strong,
                },
            );
        }
        tracing::debug!(source = ?hit.source, elapsed = ?start.elapsed(), "restored the outputs");
        Ok(())
    }

    /// End a real run: write the last-use times of the records its hits
    /// used, and trim the store if no run did within the trim interval. The
    /// run that trims also removes the other projects' directories that
    /// passed the idle limit.
    pub async fn finish_run(&self, cancel_token: &CancellationToken) {
        let used = std::mem::take(&mut *self.used.lock().unwrap_or_else(PoisonError::into_inner));
        if self.ephemeral.is_some() {
            return;
        }
        let (store, project) = (Arc::clone(&self.store), self.project.clone());
        let finished = self
            .run_off_thread(cancel_token, move || {
                let now = store::now();
                store.touch(&used, now)?;
                let limits = Limits::DEFAULT;
                let trimmed = store
                    .trim(now, &limits, |worktree| std::fs::exists(worktree).unwrap_or(true))?;
                if trimmed && let Some(project) = project {
                    project.remove_idle_siblings(limits.idle_project);
                }
                anyhow::Ok(())
            })
            .await;
        if let Some(Err(err)) = finished {
            tracing::warn!(?err, "failed to tidy the task cache");
        }
    }

    /// Keep `summary` as this worktree's last run summary, for
    /// `vp run --last-details`.
    pub fn save_summary(&self, summary: &[u8]) -> anyhow::Result<()> {
        self.store.save_summary(self.worktree.as_str(), summary, store::now())
    }

    /// The summary of this worktree's last run.
    pub fn summary(&self) -> anyhow::Result<Option<Vec<u8>>> {
        self.store.summary(self.worktree.as_str())
    }
}

/// What the local phase of a lookup found.
struct LocalLookup {
    outcome: Result<CacheHit, CacheMiss>,
    /// The selectors it tried, with the strong fingerprints they gave. The
    /// remote phase probes them while it reads the index. For a task without
    /// inference it's the empty selector alone, and the remote phase probes
    /// nothing else.
    computed: Vec<Computed>,
}

/// Whether a run that [`Stores`] `stores` stores in a remote cache that
/// authenticates with `auth`. `server_protocol` returns the protocol version
/// that the answers to the run's fetches stated, if any did.
///
/// The reference server's write policy decides for stores that carry a
/// GitHub Actions token. A pull request or a merge queue run stores once the
/// server has stated version 2: a server of version 1 keeps every run's
/// entries together, and would hand a pull request's results to the runs that
/// accept none. With other credentials the server's own policy decides, and
/// the run tries every store.
fn writes_remote(
    auth: &RemoteCacheAuth,
    stores: Stores,
    server_protocol: impl FnOnce() -> Option<u32>,
) -> bool {
    match (auth, stores) {
        (RemoteCacheAuth::GithubOidc(_), Stores::No) => false,
        (RemoteCacheAuth::GithubOidc(_), Stores::Version2) => {
            server_protocol().is_some_and(|version| version >= 2)
        }
        (RemoteCacheAuth::GithubOidc(_), Stores::Any) | (RemoteCacheAuth::Anonymous, _) => true,
    }
}

/// The local phase of a lookup: try the selectors the store's index lists
/// for the execution's weak fingerprint, the worktree's last run's first. A
/// task without inference has one selector, the empty one, and the index
/// isn't read for it.
///
/// A strong fingerprint holds a result for each state of the envs the task's
/// tools asked for. The first that the run accepts, with its archive in
/// place and its checks passing, is a hit: its tools got the envs the
/// execution has now, and the paths it wrote and then read are unchanged.
///
/// A miss is explained against this worktree's last run of the task, so the
/// reason names what changed in this checkout. A worktree without one has
/// nothing to compare with.
fn lookup_local(
    store: &LocalStore,
    worktree: &str,
    lookup: &Lookup,
) -> anyhow::Result<LocalLookup> {
    let last_run = store.last_run(worktree, &lookup.task)?;
    let candidates = lookup.local_candidates(store, worktree)?;
    let accepted = lookup.scope.accepted();
    let mut computed = Vec::with_capacity(candidates.len());
    // A result under a strong fingerprint whose checks failed.
    let mut stale = None;
    // Why a selector couldn't be observed or a result checked, such as a
    // tracked env whose value isn't valid Unicode.
    let mut unchecked = None;
    for Candidate { digest, selector: selector_bytes } in candidates {
        let selector: Selector = remote::decompress_record(&selector_bytes)?;
        let strong = match lookup.strong(&digest, &selector) {
            Ok(strong) => strong,
            Err(err) => {
                unchecked.get_or_insert(err);
                continue;
            }
        };
        let selector_bytes: Arc<[u8]> = selector_bytes.into();
        computed.push(Computed { digest, selector: Arc::clone(&selector_bytes), strong });
        for trust in &accepted {
            let mut results = store.results(trust, &strong, MAX_CANDIDATES)?;
            // The result of this worktree's last run first, so a miss is
            // explained against it.
            if let Some(last) = &last_run
                && last.trust == *trust
                && last.strong == strong
            {
                results.sort_by_key(|result| result.envs != last.envs);
            }
            for StoredResult { envs, value } in results {
                let value: CacheEntryValue = deserialize_cache(&value)?;
                if let Some(archive) = &value.output_archive
                    && !store.dir().join(archive.as_str()).as_path().exists()
                {
                    // The archive is gone, so the task runs. Its result takes
                    // this one's place.
                    if lookup.run_kind == RunKind::Real {
                        store.remove_result(trust, &strong, &envs)?;
                    }
                    continue;
                }
                let checked = match lookup.validation.check(&value) {
                    Ok(checked) => checked,
                    Err(err) => {
                        unchecked.get_or_insert(err);
                        continue;
                    }
                };
                let baseline = ExecutionCache::describe(
                    lookup.validation.file_check,
                    &lookup.key,
                    &value,
                    CacheHitSource::Local,
                    store.dir(),
                );
                if !checked.changes.is_empty() {
                    stale.get_or_insert(CacheMiss::Changed(
                        Comparison::of_value(&value, checked).with_baseline(baseline),
                    ));
                    continue;
                }
                let is_last_run = last_run.as_ref().is_some_and(|last| {
                    last.key == lookup.key_bytes
                        && last.selector == digest
                        && last.trust == *trust
                        && last.strong == strong
                        && last.envs == envs
                });
                let trust = trust.clone();
                let used = Used { weak: lookup.weak, selector: digest, trust, strong, envs };
                if lookup.run_kind == RunKind::Real && !is_last_run {
                    store.set_last_run(
                        worktree,
                        &lookup.task,
                        &lookup.key_bytes,
                        &used,
                        store::now(),
                    )?;
                }
                return Ok(LocalLookup {
                    outcome: Ok(CacheHit {
                        value,
                        source: CacheHitSource::Local,
                        baseline,
                        located: Located {
                            used,
                            pre_run: lookup.pre_run,
                            selector: selector_bytes,
                            view: None,
                            endorsement: None,
                        },
                    }),
                    computed,
                });
            }
        }
    }
    let miss = match stale {
        Some(miss) => miss,
        None => explain_local(store, last_run.as_ref(), lookup)?,
    };
    // A selector that can't be observed, or a result that can't be checked,
    // fails the lookup only when nothing else explains the miss.
    if let (Some(err), CacheMiss::NotFound) = (unchecked, &miss) {
        return Err(err);
    }
    Ok(LocalLookup { outcome: Err(miss), computed })
}

/// Why a lookup that found no result misses, from this worktree's last run
/// of the task: what changed in its key, or else in what it read.
fn explain_local(
    store: &LocalStore,
    last_run: Option<&LastRun>,
    lookup: &Lookup,
) -> anyhow::Result<CacheMiss> {
    let Some(last_run) = last_run else {
        return Ok(CacheMiss::NotFound);
    };
    if last_run.key != lookup.key_bytes {
        let old_key: CacheEntryKey = deserialize_cache(&last_run.key)?;
        return Ok(CacheMiss::Changed(Comparison::of_key(&old_key, &lookup.key)));
    }
    let Some(value_blob) = store.result(&last_run.trust, &last_run.strong, &last_run.envs)? else {
        return Ok(CacheMiss::NotFound);
    };
    let value: CacheEntryValue = deserialize_cache(&value_blob)?;
    let checked = lookup.validation.validate(&value)?;
    if checked.changes.is_empty() {
        // The last run's result still matches, and the run doesn't accept
        // it: its class isn't one this run reads, or its archive is gone.
        return Ok(CacheMiss::NotFound);
    }
    let baseline = ExecutionCache::describe(
        lookup.validation.file_check,
        &lookup.key,
        &value,
        CacheHitSource::Local,
        store.dir(),
    );
    Ok(CacheMiss::Changed(Comparison::of_value(&value, checked).with_baseline(baseline)))
}

#[cfg(test)]
mod tests {
    use std::{
        cell::RefCell,
        pin::pin,
        sync::atomic::{AtomicUsize, Ordering},
    };

    use super::*;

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

    /// A worktree keeps its last run under another spelling of its path, as
    /// when one program starts the task runner in a verbatim path on Windows
    /// and another doesn't.
    #[test]
    fn a_worktree_is_the_same_under_another_spelling() {
        let dir = tempfile::tempdir().unwrap();
        let real = AbsolutePathBuf::new(dir.path().canonicalize().unwrap()).unwrap();
        #[cfg(unix)]
        let spelled = {
            let link = real.join("link");
            std::os::unix::fs::symlink(real.as_path(), link.as_path()).unwrap();
            link
        };
        #[cfg(windows)]
        let spelled = {
            let verbatim = real.as_path().to_str().unwrap();
            AbsolutePathBuf::new(verbatim.strip_prefix(r"\\?\").unwrap().into()).unwrap()
        };
        assert_ne!(spelled, real);

        let cache = ExecutionCache::load_from_path(&real).unwrap();
        cache.save_summary(b"summary").unwrap();
        drop(cache);
        let cache = ExecutionCache::load_from_path(&spelled).unwrap();
        assert_eq!(cache.summary().unwrap().as_deref(), Some(b"summary".as_slice()));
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

    /// A pull request or a merge queue run stores with a GitHub Actions token
    /// once the server has stated version 2, and with other credentials
    /// whatever the server.
    #[test]
    fn a_run_stores_where_the_server_takes_its_stores() {
        let github = RemoteCacheAuth::GithubOidc(vt_plan::remote_cache::GithubOidcAuth {
            request_url: Arc::from("http://127.0.0.1:0/token"),
            request_token: vt_plan::remote_cache::Secret::new(Arc::from("request-token")),
            audience: Arc::from("http://127.0.0.1:0/projects/test"),
        });
        let anonymous = RemoteCacheAuth::Anonymous;
        let stated = |version: Option<u32>| move || version;
        for (auth, stores, version, writes) in [
            (&github, Stores::No, Some(2), false),
            (&github, Stores::Version2, None, false),
            (&github, Stores::Version2, Some(1), false),
            (&github, Stores::Version2, Some(2), true),
            (&github, Stores::Version2, Some(3), true),
            (&github, Stores::Any, None, true),
            (&github, Stores::Any, Some(1), true),
            (&anonymous, Stores::No, None, true),
            (&anonymous, Stores::Version2, Some(1), true),
        ] {
            assert_eq!(
                writes_remote(auth, stores, stated(version)),
                writes,
                "{auth:?} {stores:?} {version:?}"
            );
        }
    }
}
