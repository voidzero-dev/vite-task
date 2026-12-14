//! Execution cache for storing and retrieving cached command results.

pub mod archive;
pub mod display;
pub mod fs_facts;
pub mod git;
pub mod location;
pub mod model;
pub mod owned;
pub mod remote;
mod remote_lookup;
pub mod scope;
pub mod state;
mod store;
mod validation;

use std::{
    borrow::Cow,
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
    cache_metadata::{CacheMetadata, EnvValueHash, SpawnFingerprint},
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
    owned::{
        Accesses, FinishedRun, Listing, Now, OutputFilter, OwnedOutputs, RestoredResult, Restoring,
        Told,
    },
    remote::{ManifestTask, ReadError, RemoteClients, RemoteUploads, UploadError},
    remote_lookup::{Endorsement, LateReasons, RemoteView, RunManifests},
    scope::{RunScope, Stores},
    state::{Before, Classified, Owner, Run, StateFile},
    store::{Candidate, LastRun, Limits, LocalStore, OutputsRecord, Record, StoredResult, Used},
};
use super::{
    event::RunKind,
    execute::{
        fingerprint::{PathFingerprint, PostRunFingerprint, SeenPaths, TrackedEnvQuery},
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
/// [`Self::check`]): the envs the task's tools asked for, the paths the task
/// wrote and then read, and the files its run left in place. It also holds
/// what the run did to the outputs that the task's configurations had in the
/// tree, which tells a hit what to remove and what to keep.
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
    /// The files that the run left in place, each with the hash of its
    /// content, computed as an input file's is: a failed run of the same
    /// configuration wrote them, this run left them as they were, and the
    /// archive doesn't hold them (see [`owned`]). Such a file may be an
    /// output that an incremental compiler skips once it has written it, so
    /// the result is complete only next to it: a lookup takes the result
    /// where each of the files is there with this content, and a hit leaves
    /// them alone.
    pub left_in_place: BTreeMap<RelativePathBuf, u64>,
    /// What the run did to the files that the task's configurations owned
    /// when it started, its own configuration's too (see [`owned::told`]):
    /// the folders it emptied, and elsewhere each file it removed or left.
    /// A note that it left a file is kept only for a file that the archive
    /// doesn't hold. A hit removes the recorded files that the run removed and
    /// keeps the ones it left. A lookup refuses the result next to a
    /// recorded file that its archive doesn't hold and that this says
    /// nothing about (see [`owned::unsettled_folder`]).
    pub told: Told,
    /// The files that carried state into the run (see [`state`]): each with
    /// the hash of its content after the run, and whether the archive holds
    /// it. Empty for a task whose outputs aren't inferred.
    pub state: BTreeMap<RelativePathBuf, StateFile>,
    /// Whether the result is bound to the tree of its run: its archive may
    /// lack outputs that the run's tool skipped. A lookup takes such a
    /// result only where each state file is as the run left it, a hit of it
    /// removes nothing, and no remote cache gets it.
    pub bound: bool,
    /// Who produced the result.
    pub origin: Origin,
}

impl CacheEntryValue {
    /// What the result says about the files that a hit of it finds in the
    /// tree. `is_input` is [`Self::names_input`].
    fn restored<'a>(
        &'a self,
        is_input: &'a dyn Fn(&RelativePathBuf) -> bool,
    ) -> RestoredResult<'a> {
        RestoredResult {
            is_input,
            left_in_place: &self.left_in_place,
            told: &self.told,
            state: &self.state,
            bound: self.bound,
        }
    }

    /// Whether the result names `path` as an input.
    fn names_input(&self, path: &RelativePathBuf) -> bool {
        self.globbed_inputs.contains_key(path)
            || self.post_run_fingerprint.inferred_inputs.contains_key(path)
    }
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
    /// The files of the result's archive, if the lookup listed them: the
    /// restore then doesn't read the archive for them again.
    pub(crate) archive_files: Option<Vec<RelativePathBuf>>,
    /// In a dry run, whether a hit of the result removes a file from the
    /// worktree though the result has no archive to restore (see
    /// [`owned::removes_any`]): the plan of the dry run counts such a hit
    /// as a step that writes files. A real run doesn't ask, and its hit
    /// leaves this unset.
    pub removes_outputs: bool,
    /// In a dry run, what may keep a real run from taking the hit: the
    /// result is in the remote cache, a check of it against the worktree
    /// needs the files of its archive, which a dry run doesn't download,
    /// and without them the check refuses the result (see
    /// [`Lookup::refused_in_tree`]). A real run downloads the archive and
    /// then takes the result or runs the task.
    pub unchecked: Option<Comparison>,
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
    /// A folder holds an output of another run of the task that the cached
    /// run doesn't have, and the cached run doesn't tell whether a run
    /// removes that file or leaves it: it met none there. The task runs
    /// next to the file, and its result tells. `folder` is relative to the
    /// workspace root, and empty for the root itself.
    OutputFolder { folder: RelativePathBuf },
    /// A file in the workspace holds state that a tool of the task keeps
    /// from run to run, such as a compiler's build info, and the cached run
    /// knows nothing about the file: its outputs may not go with it. `path`
    /// is relative to the workspace root.
    UncoveredState { path: RelativePathBuf },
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
            Self::OutputFolder { folder } => (9, exact(folder.as_str()), 0),
            Self::UncoveredState { path } => (10, exact(path.as_str()), 0),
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

/// On-disk schema version of the cache: the layout of the results database
/// and the archives, the encoding of their records, and what a fingerprint
/// covers.
///
/// Bump this whenever any of them changes in an incompatible way.
///
/// The version names the folder of the results (see
/// [`cache_schema_dir_name`], e.g. `v30`) and is hashed into every record's
/// key (see [`model`]). Vite+ builds that pin different versions never open
/// each other's database and share no remote entries: each keeps its own
/// cache warm across branch switches, and a cache from a different version is
/// ignored rather than aborting the run. Bumping the version starts with no
/// results.
///
/// The worktree records have a version and a folder of their own (see
/// [`owned::WORKTREE_RECORDS_VERSION`]), so a new cache version keeps them:
/// its runs still know which files in a tree the task runner put there.
const CACHE_SCHEMA_VERSION: u32 = 30;

/// Name of the per-version subdirectory (e.g. `v30`) under the task-cache
/// directory that holds the database and output archives for the current
/// [`CACHE_SCHEMA_VERSION`].
pub fn cache_schema_dir_name() -> Str {
    vt_str::format!("v{CACHE_SCHEMA_VERSION}")
}

/// Name of the subdirectory (e.g. `v1`) that holds the worktree records of
/// the current [`owned::WORKTREE_RECORDS_VERSION`] (see
/// [`location::StoreLocation::records_dir`]).
pub fn worktree_records_dir_name() -> Str {
    vt_str::format!("v{}", owned::WORKTREE_RECORDS_VERSION)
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
    /// Validate `cache_value` as [`CacheEntryValue::validate`] does, with
    /// `seen`, the paths the lookup read already.
    fn validate(&self, cache_value: &CacheEntryValue, seen: &SeenPaths) -> anyhow::Result<Checked> {
        cache_value.validate(
            &self.unfiltered_envs,
            &self.globbed_inputs,
            &self.input_negative_globs,
            &self.workspace_root,
            self.cache_root.as_deref(),
            self.file_check,
            seen,
        )
    }

    /// Run the checks of `cache_value`, as [`CacheEntryValue::check`] does,
    /// with `seen`, the paths the lookup read already.
    fn check(&self, cache_value: &CacheEntryValue, seen: &SeenPaths) -> anyhow::Result<Checked> {
        cache_value.check(
            &self.unfiltered_envs,
            &self.input_negative_globs,
            &self.workspace_root,
            self.cache_root.as_deref(),
            self.file_check,
            seen,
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
    /// See [`Self::records`]. Read when the first result passes its checks.
    records: OnceLock<Vec<(Digest, OwnedOutputs)>>,
    /// See [`Self::intact_outputs`].
    intact: OnceLock<IntactOutputs>,
}

impl Lookup {
    /// Compare `cache_value` with the current execution, as
    /// [`CacheEntryValue::validate`] does. The paths that the lookup's
    /// selectors named are hashed already, and aren't hashed again.
    fn validate(&self, cache_value: &CacheEntryValue) -> anyhow::Result<Checked> {
        self.validation.validate(cache_value, self.observer.seen())
    }

    /// Run the checks of `cache_value`, as [`CacheEntryValue::check`] does.
    /// The results that the lookup checks share the paths it read, in both
    /// phases, so a file that several of them name is hashed once.
    fn check(&self, cache_value: &CacheEntryValue) -> anyhow::Result<Checked> {
        self.validation.check(cache_value, self.observer.seen())
    }

    /// The files that each configuration of the lookup's task owns in
    /// `worktree`, as the store records them. The store is read once for the
    /// lookup: both phases and every result they check share the answer.
    fn records(&self, store: &LocalStore, worktree: &str) -> &[(Digest, OwnedOutputs)] {
        self.records.get_or_init(|| task_outputs(store, worktree, &self.task))
    }

    /// What a scan of [`Self::records`] finds: the files that are as
    /// recorded, each looked at once for the lookup. A real run's scan drops
    /// the entries of the other files from the store (see [`scan`]).
    fn intact_outputs(&self, store: &LocalStore, worktree: &str) -> &IntactOutputs {
        self.intact.get_or_init(|| {
            let records = self.records(store, worktree);
            let prune = (self.run_kind == RunKind::Real).then_some(&self.task[..]);
            let mut now = Now::new(&self.validation.workspace_root);
            scan(store, worktree, records, &mut now, prune)
        })
    }

    /// The record that the configuration `config` has in `worktree`, if it
    /// has one: among [`Self::records`], or read from the store for a
    /// configuration that ran under another task alone.
    fn record_of(
        &self,
        store: &LocalStore,
        worktree: &str,
        config: &Digest,
    ) -> Option<Cow<'_, OwnedOutputs>> {
        let linked = self.records(store, worktree).iter().find(|(owner, _)| owner == config);
        if let Some((_, record)) = linked {
            return Some(Cow::Borrowed(record));
        }
        let stored = store.config_outputs(worktree, config);
        stored
            .and_then(|files| files.as_deref().map(OwnedOutputs::decode).transpose())
            .inspect_err(|err| tracing::debug!(?err, "failed to read a configuration's record"))
            .ok()
            .flatten()
            .map(Cow::Owned)
    }

    /// The file that keeps the lookup from taking `value`, if one does (see
    /// [`state::uncovered`]): it is in the workspace, the record of the
    /// result's configuration, `config`, lists it as state of the
    /// configuration's last run, and the result accounts for it neither as a
    /// state file, nor as an input, nor as a file its run left in place, nor
    /// as a file of its archive, `archive`.
    fn uncovered_state(
        &self,
        store: &LocalStore,
        worktree: &str,
        config: &Digest,
        value: &CacheEntryValue,
        archive: &ArchiveFiles,
    ) -> Option<RelativePathBuf> {
        let record = self.record_of(store, worktree, config)?;
        uncovered_state(&record, value, &self.validation.workspace_root, archive)
    }

    /// The folder that keeps the lookup from taking `value`, if one does
    /// (see [`owned::unsettled_folder`]): it holds an output of a
    /// configuration of the task, the result's own or another, that the
    /// result's archive, `archive`, doesn't hold and that the result's run
    /// tells nothing about. `config` names the result's configuration.
    ///
    /// The archive is read only when a file in the worktree is left to
    /// settle.
    fn unsettled_folder(
        &self,
        store: &LocalStore,
        worktree: &str,
        config: &Digest,
        value: &CacheEntryValue,
        archive: &ArchiveFiles,
    ) -> Option<RelativePathBuf> {
        let is_input = |path: &RelativePathBuf| value.names_input(path);
        let result = value.restored(&is_input);
        let unsettled = self.settle(store, worktree, config, |records, filter| {
            owned::unsettled_folder(records, filter, result, || archive.get())
        });
        unsettled.flatten()
    }

    /// Whether a hit of `value` removes a file from `worktree` though it
    /// restores none (see [`owned::removes_any`]): `value` has no archive,
    /// and its run removed a file that a configuration of the task, the
    /// result's own or another, has recorded there. `archive` is the
    /// result's archive.
    ///
    /// Only the plan of a dry run has a use for the answer: a step that
    /// waits on such a hit may find other files than the ones that are
    /// there now. So the lookup of a real run looks for none, and the
    /// answer is `false` there.
    fn removes_outputs(
        &self,
        store: &LocalStore,
        worktree: &str,
        value: &CacheEntryValue,
        archive: &ArchiveFiles,
    ) -> bool {
        if self.run_kind != RunKind::Dry || value.output_archive.is_some() || value.bound {
            return false;
        }
        let Some(config) = self.configuration_of(value) else { return false };
        let is_input = |path: &RelativePathBuf| value.names_input(path);
        let result = value.restored(&is_input);
        let removes = self.settle(store, worktree, &config, |records, filter| {
            owned::removes_any(records, filter, result, || archive.get())
        });
        removes.unwrap_or(false)
    }

    /// Call `settle` with what settles the recorded files next to a result
    /// of the configuration `config` (see [`owned`]): the records
    /// that the configurations of the task have in `worktree`, the result's
    /// own among them, each as a scan left it, and the task's `output`
    /// config. `None` if no record owns a file there, or if the `output`
    /// config doesn't compile.
    fn settle<T>(
        &self,
        store: &LocalStore,
        worktree: &str,
        config: &Digest,
        settle: impl FnOnce(&[&OwnedOutputs], &OutputFilter<'_>) -> T,
    ) -> Option<T> {
        let intact = self.intact_outputs(store, worktree);
        let mut records = intact.records_of_task();
        // The result's configuration may have run under another task alone.
        let unlinked = if intact.record_of(config).is_none() {
            let record = self.record_of(store, worktree, config);
            record.map(|record| record.intact(&self.validation.workspace_root))
        } else {
            None
        };
        records.extend(unlinked.as_ref());
        if records.iter().all(|record| record.owns_nothing()) {
            return None;
        }
        let filter = OutputFilter::new(&self.key.output_config)
            .inspect_err(|err| tracing::debug!(?err, "failed to compile the output globs"))
            .ok()?;
        Some(settle(&records, &filter))
    }

    /// The miss of a lookup that refused `value` over `folder` (see
    /// [`Self::unsettled_folder`]).
    fn refused(value: &CacheEntryValue, folder: RelativePathBuf) -> Comparison {
        Comparison::new(vec![Change::OutputFolder { folder }], Some(value.duration), false)
    }

    /// What keeps the lookup from taking `value` once its checks passed, if
    /// anything does: state in the workspace that the result doesn't cover
    /// (see [`Self::uncovered_state`]), or a folder (see
    /// [`Self::unsettled_folder`]). `archive` is the result's archive. A hit
    /// of a result that is bound to its tree removes nothing, so no folder
    /// keeps the lookup from taking one.
    ///
    /// The result's configuration is the lookup's key with the envs that the
    /// tools of the result's run asked for, as the run recorded its files
    /// under it (see [`model::configuration_of`]).
    fn refused_in_tree(
        &self,
        store: &LocalStore,
        worktree: &str,
        value: &CacheEntryValue,
        archive: &ArchiveFiles,
    ) -> Option<Comparison> {
        let config = self.configuration_of(value)?;
        if let Some(path) = self.uncovered_state(store, worktree, &config, value, archive) {
            let changes = vec![Change::UncoveredState { path }];
            return Some(Comparison::new(changes, Some(value.duration), false));
        }
        if value.bound {
            return None;
        }
        let folder = self.unsettled_folder(store, worktree, &config, value, archive)?;
        Some(Self::refused(value, folder))
    }

    /// The configuration of the result `value` (see
    /// [`model::configuration_of`]). `None` if it can't be named.
    fn configuration_of(&self, value: &CacheEntryValue) -> Option<Digest> {
        model::configuration_of(&self.key_bytes, &value.post_run_fingerprint)
            .inspect_err(|err| tracing::debug!(?err, "failed to name a result's configuration"))
            .ok()
    }

    /// What keeps the lookup from taking `value`, a result in `store` whose
    /// checks gave `checked`, if anything does: a change that the checks
    /// found, or what [`Self::refused_in_tree`] finds. `archive` is the
    /// result's archive.
    fn refusal(
        &self,
        store: &LocalStore,
        worktree: &str,
        value: &CacheEntryValue,
        checked: Checked,
        archive: &ArchiveFiles,
    ) -> Option<Comparison> {
        if !checked.changes.is_empty() {
            return Some(Comparison::of_value(value, checked));
        }
        self.refused_in_tree(store, worktree, value, archive)
    }

    /// The strong fingerprint that the selector `digest` gives in the current
    /// workspace.
    fn strong(&self, digest: &Digest, selector: &Selector) -> anyhow::Result<Digest> {
        let observations = self.observer.observe(selector)?;
        Ok(model::strong_fingerprint(&self.pre_run, digest, &observations)?)
    }

    /// Name `used`, the records that a real run's hit of the local store
    /// used, as `worktree`'s last run of the task, unless `last_run` names
    /// them already. A dry run writes nothing.
    fn set_last_run(
        &self,
        store: &LocalStore,
        worktree: &str,
        last_run: Option<&LastRun>,
        used: &Used,
    ) -> anyhow::Result<()> {
        let is_last_run = last_run.is_some_and(|last| {
            let names_used = last.selector == used.selector
                && last.trust == used.trust
                && last.strong == used.strong
                && last.envs == used.envs;
            names_used && last.key == self.key_bytes
        });
        if self.run_kind == RunKind::Real && !is_last_run {
            store.set_last_run(worktree, &self.task, &self.key_bytes, used, store::now())?;
        }
        Ok(())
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

/// The files that the archive at `path` holds, each relative to the
/// workspace root.
fn files_of_archive(path: &AbsolutePath) -> anyhow::Result<Vec<RelativePathBuf>> {
    let listed = archive::list_output_files(path)?;
    Ok(listed.iter().filter_map(|path| RelativePathBuf::new(path.as_str()).ok()).collect())
}

/// The files of a result's archive, listed when a lookup first asks for
/// them and at most once: the checks of one result share the list, and so
/// does the restore of a hit.
struct ArchiveFiles {
    archive: Archive,
    /// `None` if the archive can't be listed.
    listed: OnceLock<Option<Vec<RelativePathBuf>>>,
}

/// Where the archive of a result is.
enum Archive {
    /// The result has none.
    None,
    /// In the local store, at this path.
    Stored(AbsolutePathBuf),
    /// In the remote cache alone: a dry run doesn't download it, so its
    /// files can't be listed.
    NotDownloaded,
}

impl ArchiveFiles {
    /// The archive of `value`, a result in the store in the folder `dir`.
    fn of(dir: &AbsolutePath, value: &CacheEntryValue) -> Self {
        let path = value.output_archive.as_ref().map(|archive| dir.join(archive.as_str()));
        Self { archive: path.map_or(Archive::None, Archive::Stored), listed: OnceLock::new() }
    }

    /// The archive of `value`, a result in the remote cache, as a dry run
    /// has it: a result without an archive holds no file, and the archive
    /// of any other result isn't downloaded.
    const fn not_downloaded(value: &CacheEntryValue) -> Self {
        let archive =
            if value.output_archive.is_some() { Archive::NotDownloaded } else { Archive::None };
        Self { archive, listed: OnceLock::new() }
    }

    fn listed(&self) -> Option<&Vec<RelativePathBuf>> {
        let list = || match &self.archive {
            Archive::None => Some(Vec::new()),
            // An archive that can't be listed fails the restore, which
            // reports it.
            Archive::Stored(path) => files_of_archive(path)
                .inspect_err(|err| tracing::debug!(?err, "failed to list the outputs"))
                .ok(),
            Archive::NotDownloaded => None,
        };
        self.listed.get_or_init(list).as_ref()
    }

    /// The files of the archive: none if it can't be listed.
    fn get(&self) -> &[RelativePathBuf] {
        self.listed().map_or(&[], Vec::as_slice)
    }

    /// Whether a check asked for the files of an archive that isn't
    /// downloaded. It got none, so what it found may differ from what the
    /// archive's files give: the files that an archive holds only settle
    /// more, so a check that passes without them passes with them, and one
    /// that refuses without them may pass.
    fn asked_without_archive(&self) -> bool {
        matches!(self.archive, Archive::NotDownloaded) && self.listed.get().is_some()
    }

    /// The list, if a check asked for it and the archive could be listed.
    fn into_listed(self) -> Option<Vec<RelativePathBuf>> {
        self.listed.into_inner().flatten()
    }
}

/// The first file under `workspace_root` that `record`, the record of the
/// configuration of the result `value`, lists as state of the
/// configuration's last run, carried into it or made by it, and that the
/// result doesn't account for (see [`state::uncovered`]). `archive` is the
/// result's archive, which is read only for a file that nothing else in the
/// result names.
fn uncovered_state(
    record: &OwnedOutputs,
    value: &CacheEntryValue,
    workspace_root: &AbsolutePath,
    archive: &ArchiveFiles,
) -> Option<RelativePathBuf> {
    let exists =
        |path: &RelativePathBuf| owned::Stamp::of(&workspace_root.join(path.as_str())).is_some();
    let covers = |path: &RelativePathBuf| {
        value.state.contains_key(path)
            || value.left_in_place.contains_key(path)
            || value.names_input(path)
            || archive.get().contains(path)
    };
    state::uncovered(record.state_files(), exists, covers).cloned()
}

/// What a scan found of the records that the configurations of a task have
/// in a worktree, at one time. A run takes it right before it starts (see
/// [`ExecutionCache::intact_outputs`]), and a lookup when a result passes
/// its checks next to recorded files.
#[derive(Debug, Default)]
pub struct IntactOutputs {
    records: Vec<Scanned>,
    /// For the scan before a run: what the folders of the recorded files
    /// held (see [`Listing`]).
    listing: Listing,
}

/// A configuration's record, as a scan found it.
#[derive(Debug)]
struct Scanned {
    config: Digest,
    /// Whether the scan's task ran or hit under the configuration. The scan
    /// before a run also looks at the record of the configuration that the
    /// run is likely to have, which another task may have left.
    linked: bool,
    /// Every entry of the record, with what was at its path.
    before: Before,
    /// The record as the scan left it: the owned files that were as
    /// recorded, and the state entries whose files were there.
    intact: OwnedOutputs,
}

impl IntactOutputs {
    /// The record of `config` as the scan left it, if the scan saw it.
    fn record_of(&self, config: &Digest) -> Option<&OwnedOutputs> {
        self.records.iter().find(|scanned| scanned.config == *config).map(|scanned| &scanned.intact)
    }

    /// The records of the configurations that the scan's task ran or hit
    /// under, each as the scan left it.
    fn records_of_task(&self) -> Vec<&OwnedOutputs> {
        self.records
            .iter()
            .filter(|scanned| scanned.linked)
            .map(|scanned| &scanned.intact)
            .collect()
    }

    /// The records next to a run of `config`, each as the scan left it:
    /// the one of `config` itself and those of its siblings. Their files
    /// are the recorded files that the run found (see [`owned::told`]).
    fn recorded(&self, config: &Digest) -> impl Iterator<Item = &OwnedOutputs> {
        let relevant =
            self.records.iter().filter(|scanned| scanned.linked || scanned.config == *config);
        relevant.map(|scanned| &scanned.intact)
    }

    /// The configurations of the task next to a run of `config` that is
    /// done: `config` itself and its siblings, each with its record before
    /// the run, and with whether `now` still finds one of its files as
    /// recorded (see [`state::classify`]).
    fn owners(&self, config: &Digest, now: &mut Now<'_>) -> Vec<Owner<'_>> {
        let relevant =
            self.records.iter().filter(|scanned| scanned.linked || scanned.config == *config);
        relevant
            .map(|scanned| Owner {
                own: scanned.config == *config,
                before: &scanned.before,
                left_intact: scanned.intact.has_intact_file(now),
            })
            .collect()
    }
}

/// Scan `records`, the records that the configurations of a task have in
/// `worktree`, against the files that `now` finds. Each path is looked at
/// once, however many records name it.
///
/// With `prune`, the encoded identity of the task, the scan is a real run's:
/// it writes each record back without the owned files that are no longer as
/// recorded and without the state entries whose files are gone, and deletes
/// a record that this leaves empty (see [`owned`]). So the next scan looks
/// at the files that are in the tree, whatever the number of configurations
/// that ran there.
fn scan(
    store: &LocalStore,
    worktree: &str,
    records: &[(Digest, OwnedOutputs)],
    now: &mut Now<'_>,
    prune: Option<&[u8]>,
) -> IntactOutputs {
    let scanned = records.iter().map(|(config, record)| {
        let before = record.before(now);
        let intact = record.scanned(now);
        if let Some(task) = prune
            && intact != *record
        {
            save_outputs(store, worktree, task, config, &intact);
        }
        Scanned { config: *config, linked: true, before, intact }
    });
    IntactOutputs { records: scanned.collect(), listing: Listing::default() }
}

/// Keep `next` as the record that `config` has in `worktree`, with the task
/// named by `task` as one that ran or hit under it. A record that holds
/// nothing is deleted.
fn save_outputs(
    store: &LocalStore,
    worktree: &str,
    task: &[u8],
    config: &Digest,
    next: &OwnedOutputs,
) {
    let files = if next.is_empty() { Ok(None) } else { next.encode().map(Some) };
    let saved = files.and_then(|files| {
        let record = OutputsRecord { worktree, task, config, files: files.as_deref() };
        store.record_outputs(&record, store::now())
    });
    if let Err(err) = saved {
        // A file that isn't recorded stays where it is.
        tracing::warn!(?err, "failed to record the files a task put into the worktree");
    }
}

/// What recording the files of a finished run gave (see
/// [`ExecutionCache::record_owned_outputs`]).
#[derive(Debug)]
pub struct RecordedRun {
    /// The files the run's configuration owns now that the run is done,
    /// which the archive of a successful run's result takes.
    pub owned: OwnedOutputs,
    /// What the run did to the files that the task's configurations owned
    /// when it started, for the run's result (see
    /// [`CacheEntryValue::told`]).
    pub told: Told,
    /// For a task with inferred outputs whose run tracking recorded in
    /// full: the files that carried state into the run, and whether its
    /// result is whole (see [`state`]).
    pub classified: Option<Classified>,
}

/// The files that each configuration of the task named by `task` owns in
/// `worktree`, for those that own any: none if they can't be read.
fn task_outputs(store: &LocalStore, worktree: &str, task: &[u8]) -> Vec<(Digest, OwnedOutputs)> {
    let read = || -> anyhow::Result<Vec<(Digest, OwnedOutputs)>> {
        let stored = store.task_outputs(worktree, task)?;
        stored
            .into_iter()
            .map(|(config, files)| Ok((config, OwnedOutputs::decode(&files)?)))
            .collect()
    };
    read().unwrap_or_else(|err| {
        tracing::warn!(?err, "failed to read the files a task put into the worktree");
        Vec::new()
    })
}

/// Where a store keeps its records, and whose they are.
pub struct CacheOptions {
    /// The folder that holds the results database and the output archives.
    pub dir: AbsolutePathBuf,
    /// The folder that holds the worktree records (see [`owned`]).
    pub records_dir: AbsolutePathBuf,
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
                records_dir: path.join(location::WORKTREE_RECORDS_DIR),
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
    /// names. The folder holds the results and the worktree records. The
    /// run still restores from the remote cache and stores to it.
    pub fn open_ephemeral(
        options: CacheOptions,
        tls: impl FnOnce() -> TlsConfig + Send + 'static,
    ) -> anyhow::Result<Self> {
        let folder = tempfile::Builder::new().prefix("vp-task-cache-").tempdir()?;
        let dir = AbsolutePathBuf::new(folder.path().to_path_buf())
            .ok_or_else(|| anyhow::anyhow!("the temporary folder's path isn't absolute"))?;
        let records_dir = dir.join(location::WORKTREE_RECORDS_DIR);
        let mut cache =
            Self::open(CacheOptions { dir, records_dir, project: None, ..options }, tls)?;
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
        let CacheOptions {
            dir,
            records_dir,
            workspace_root,
            envs,
            repository,
            project,
            no_backoff,
        } = options;
        tracing::info!("Opening the task cache at {}", dir.as_path().display());
        let store = LocalStore::open(&dir, &records_dir)?;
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

    /// The folder that holds the results database and the output archives.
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
            observer: Observer::new(
                input_negative_globs,
                Arc::clone(workspace_root),
                cache_root,
                Arc::clone(globbed_inputs),
            ),
            includes_auto: cache_metadata.input_config.includes_auto,
            run_kind,
            records: OnceLock::new(),
            intact: OnceLock::new(),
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
        // A result that is bound to the tree of its run is of use next to
        // that tree's state files alone, and stays in the local store.
        if cache_value.bound {
            return Ok(upload_error);
        }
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

    /// The files that the configuration `config` owns in this worktree (see
    /// [`owned`]): none if they can't be read.
    fn owned_outputs(&self, config: &Digest) -> OwnedOutputs {
        let stored = self.store.config_outputs(self.worktree.as_str(), config);
        match stored.and_then(|files| files.as_deref().map(OwnedOutputs::decode).transpose()) {
            Ok(owned) => owned.unwrap_or_default(),
            Err(err) => {
                tracing::warn!(?err, "failed to read the files a task put into the worktree");
                OwnedOutputs::default()
            }
        }
    }

    /// Keep `next` as the files that `config` owns in this worktree, with
    /// the task named by `task` as one that ran or hit under it.
    fn save_owned_outputs(&self, task: &[u8], config: &Digest, next: &OwnedOutputs) {
        save_outputs(&self.store, self.worktree.as_str(), task, config, next);
    }

    /// What a scan finds of the records that the configurations of
    /// `cache_metadata`'s task have in `workspace_root`, taken right before
    /// a run of the task starts, with what the folders of their files hold
    /// (see [`Listing`]). The scan drops the entries whose files are no
    /// longer as recorded from the store (see [`scan`]).
    /// [`Self::record_owned_outputs`] tells from it what the run did to the
    /// recorded files, and which files carried state into the run.
    pub fn intact_outputs(
        &self,
        cache_metadata: &CacheMetadata,
        workspace_root: &AbsolutePath,
    ) -> IntactOutputs {
        let scanned = (|| {
            let task = serialize_cache(&cache_metadata.execution_cache_key)?;
            // The run's configuration is known once its tools told which
            // envs they asked for. Most ask for none, which names this one.
            // Another task with the same command may have left its record.
            let key = serialize_cache(&CacheEntryKey::from_metadata(cache_metadata))?;
            let likely = model::configuration(&key, &BTreeMap::new(), &BTreeMap::new())?;
            anyhow::Ok(self.intact_outputs_of(&task, Some(&likely), workspace_root))
        })();
        scanned.unwrap_or_else(|err| {
            tracing::warn!(?err, "failed to read the files a task put into the worktree");
            IntactOutputs::default()
        })
    }

    /// The scan of [`Self::intact_outputs`], of the records of the task
    /// named by `task`, and of the record of `likely` if the task has none
    /// under it: the configuration that the run is likely to have.
    fn intact_outputs_of(
        &self,
        task: &[u8],
        likely: Option<&Digest>,
        workspace_root: &AbsolutePath,
    ) -> IntactOutputs {
        let worktree = self.worktree.as_str();
        let records = task_outputs(&self.store, worktree, task);
        let mut now = Now::new(workspace_root);
        let mut scanned = scan(&self.store, worktree, &records, &mut now, Some(task));
        if let Some(likely) = likely
            && scanned.record_of(likely).is_none()
        {
            let record = self.owned_outputs(likely);
            scanned.records.push(Scanned {
                config: *likely,
                linked: false,
                before: record.before(&mut now),
                intact: record.scanned(&mut now),
            });
        }
        scanned.listing =
            Listing::of(&mut now, scanned.records.iter().map(|scanned| &scanned.intact));
        scanned
    }

    /// Record the files that a finished run put into `workspace_root` (see
    /// [`owned`]), whatever its exit status, under the run's configuration:
    /// the key of `cache_metadata` with `tracked_envs` and
    /// `tracked_env_queries`, the envs the run's tools asked for (see
    /// [`model::configuration`]). A hit of the run's result names the same
    /// configuration. `before` is what [`Self::intact_outputs`] returned
    /// before the run started.
    ///
    /// Returns the files the configuration owns there now, with what the
    /// run did to the files of its siblings: `None` if they can't be told.
    pub fn record_owned_outputs(
        &self,
        cache_metadata: &CacheMetadata,
        tracked_envs: &BTreeMap<Str, Option<EnvValueHash>>,
        tracked_env_queries: &BTreeMap<TrackedEnvQuery, BTreeMap<Str, EnvValueHash>>,
        run: &FinishedRun<'_>,
        before: &IntactOutputs,
        workspace_root: &AbsolutePath,
    ) -> Option<RecordedRun> {
        let recorded = (|| {
            let task = serialize_cache(&cache_metadata.execution_cache_key)?;
            let key = serialize_cache(&CacheEntryKey::from_metadata(cache_metadata))?;
            let config = model::configuration(&key, tracked_envs, tracked_env_queries)?;
            let filter = OutputFilter::new(&cache_metadata.output_config)?;
            anyhow::Ok(self.record_run(&task, &config, &filter, run, before, workspace_root))
        })();
        recorded
            .inspect_err(|err| {
                tracing::warn!(?err, "failed to record the files a task put into the worktree");
            })
            .ok()
    }

    /// [`Self::record_owned_outputs`], for a run of `config` under the task
    /// named by `task`, whose `output` config is `filter`.
    ///
    /// The files of `before` that `config` and its siblings owned tell what
    /// the run did to them: empty a folder, or remove or leave a single
    /// file (see [`owned::told`]). The result of the run keeps that,
    /// so only a run that succeeds has a use for it. The records of `before`
    /// also tell which of the files that the run read and wrote carried
    /// state into it (see [`state`]). The files are looked at once for all
    /// of it.
    fn record_run(
        &self,
        task: &[u8],
        config: &Digest,
        filter: &OutputFilter<'_>,
        run: &FinishedRun<'_>,
        before: &IntactOutputs,
        workspace_root: &AbsolutePath,
    ) -> RecordedRun {
        let mut now = Now::new(workspace_root);
        // The scan before the run left the record without the files that
        // had changed by then: the run started without them.
        let previous =
            before.record_of(config).cloned().unwrap_or_else(|| self.owned_outputs(config));
        let classified = match run.accesses {
            Accesses::Recorded(tracked) => {
                let owners = before.owners(config, &mut now);
                let facts = Run::look(&tracked, &owners, &mut now);
                Some(state::classify(&facts, &owners))
            }
            Accesses::NotInferred | Accesses::Unrecorded => None,
        };
        let owned = previous.after_run_at(filter, run, classified.as_ref(), &mut now);
        let told = owned::told(&mut now, before.recorded(config), filter, &before.listing, run);
        self.save_owned_outputs(task, config, &owned);
        RecordedRun { owned, told, classified }
    }

    /// Start a restore of `result`, a result of `config` whose archive
    /// holds `archive_files`, under the task named by `task`: remove the
    /// recorded files that the result's run removed (see
    /// [`OwnedOutputs::begin_restore_at`]). [`Self::finish_restore`] records
    /// what the restore left.
    ///
    /// The restore scans the records of the task's other configurations
    /// too: it drops the entries whose files are no longer as recorded, and
    /// those of the files it removes. Each path is looked at once.
    fn begin_restore(
        &self,
        task: &[u8],
        config: &Digest,
        filter: &OutputFilter<'_>,
        archive_files: &[RelativePathBuf],
        result: RestoredResult<'_>,
        workspace_root: &AbsolutePath,
    ) -> anyhow::Result<Restoring> {
        let mut records = task_outputs(&self.store, self.worktree.as_str(), task);
        let own = records.iter().position(|(owner, _)| owner == config);
        let own = own.map_or_else(|| self.owned_outputs(config), |own| records.swap_remove(own).1);
        let mut now = Now::new(workspace_root);
        // Whether a file that is in the way is the cache's goes by every
        // entry, changed since or not.
        let siblings: Vec<&OwnedOutputs> = records.iter().map(|(_, outputs)| outputs).collect();
        let restoring = own.begin_restore_at(&siblings, filter, archive_files, result, &mut now)?;
        for (sibling, record) in &records {
            let left = record.scanned(&mut now).without(restoring.removed());
            if left != *record {
                self.save_owned_outputs(task, sibling, &left);
            }
        }
        Ok(restoring)
    }

    /// Record what the restore `restoring` of a result of `config` left in
    /// `workspace_root`, once its archive is unpacked.
    fn finish_restore(
        &self,
        task: &[u8],
        config: &Digest,
        restoring: Restoring,
        workspace_root: &AbsolutePath,
    ) {
        let restored = restoring.finish(workspace_root);
        self.save_owned_outputs(task, config, &restored);
    }

    /// Restore the output files of `hit` into `workspace_root`, which leaves
    /// the outputs there as the run of the hit's result left them. First it
    /// removes the files that `hit` doesn't have among those the task's
    /// configurations put there earlier, where the result's run removed
    /// them: one by one, or with the folder it emptied (see [`owned`]). The
    /// files that the run left stay, and so do the files that `hit` names as
    /// left in place: the lookup found each with the content the result's
    /// run left. A result that is bound to the tree of its run removes
    /// nothing (see [`state`]).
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

        // The lookup listed the archive if one of its checks needed the
        // files.
        let listed;
        let archive_files = match (&hit.archive_files, &archive_path) {
            (Some(archive_files), _) => &archive_files[..],
            (None, Some(archive_path)) => {
                listed = files_of_archive(archive_path)
                    .map_err(|err| unpack_failed(archive_path, err))?;
                &listed[..]
            }
            (None, None) => &[],
        };
        // The run that stored the result recorded its files under the same
        // key and envs.
        let key_bytes = serialize_cache(&CacheEntryKey::from_metadata(cache_metadata))?;
        let value = &hit.value;
        let config = model::configuration_of(&key_bytes, &value.post_run_fingerprint)?;
        let is_input = |path: &RelativePathBuf| value.names_input(path);
        let restoring = self.begin_restore(
            &task,
            &config,
            &OutputFilter::new(&cache_metadata.output_config)?,
            archive_files,
            value.restored(&is_input),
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
        self.finish_restore(&task, &config, restoring, workspace_root);

        let Located { used, pre_run, selector, .. } = &hit.located;
        self.used.lock().unwrap_or_else(PoisonError::into_inner).push(used.clone());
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
        // A result that is bound to its tree stays in the local store, so
        // the run's manifest doesn't list it.
        if !hit.value.bound
            && let Some(remote_config) = self.written_remote(cache_metadata, &scope)
        {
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
    /// used, say that a run used this worktree, and trim each of the
    /// store's databases if no run did within the trim interval. The run
    /// that trims the results also removes the other projects' directories
    /// that passed the idle limit.
    pub async fn finish_run(&self, cancel_token: &CancellationToken) {
        let used = std::mem::take(&mut *self.used.lock().unwrap_or_else(PoisonError::into_inner));
        if self.ephemeral.is_some() {
            return;
        }
        let (store, project) = (Arc::clone(&self.store), self.project.clone());
        let worktree = self.worktree.clone();
        let finished = self
            .run_off_thread(cancel_token, move || {
                let now = store::now();
                let limits = Limits::DEFAULT;
                let exists = |worktree: &str| std::fs::exists(worktree).unwrap_or(true);
                // The records are trimmed whatever happens to the results.
                let records = store.trim_records(now, &limits, worktree.as_str(), exists);
                store.touch(&used, now)?;
                if store.trim(now, &limits, exists)?
                    && let Some(project) = project
                {
                    project.remove_idle_siblings(limits.idle_project);
                }
                records?;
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
/// Two more things can refuse it: the workspace holds state of a tool that
/// the result doesn't cover (see [`Lookup::uncovered_state`]), or it holds
/// an output of a configuration of the task that the result lacks and that
/// its run tells nothing about (see [`Lookup::unsettled_folder`]).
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
                let checked = match lookup.check(&value) {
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
                let archive = ArchiveFiles::of(store.dir(), &value);
                // After a refusal the task runs, and its result takes this
                // one's place.
                let refusal = lookup.refusal(store, worktree, &value, checked, &archive);
                if let Some(refusal) = refusal {
                    stale.get_or_insert(CacheMiss::Changed(refusal.with_baseline(baseline)));
                    continue;
                }
                let trust = trust.clone();
                let used = Used { weak: lookup.weak, selector: digest, trust, strong, envs };
                lookup.set_last_run(store, worktree, last_run.as_ref(), &used)?;
                let removes_outputs = lookup.removes_outputs(store, worktree, &value, &archive);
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
                        archive_files: archive.into_listed(),
                        removes_outputs,
                        unchecked: None,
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
    let checked = lookup.validate(&value)?;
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
        sync::atomic::{AtomicU64, AtomicUsize, Ordering},
        time::UNIX_EPOCH,
    };

    use super::{owned::Fate, state::Tracked, *};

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

    /// A workspace in a temporary folder with its cache, as the modes of one
    /// build tool use it.
    struct Worktree {
        _folder: tempfile::TempDir,
        root: AbsolutePathBuf,
        /// The store's folder, kept until the last worktree that uses it
        /// goes.
        store: Arc<tempfile::TempDir>,
        cache: ExecutionCache,
        output_config: ResolvedGlobConfig,
    }

    impl Worktree {
        /// A worktree with a store of its own.
        fn new() -> Self {
            Self::on(Arc::new(tempfile::tempdir().unwrap()))
        }

        /// Another worktree that uses the store of this one.
        fn second(&self) -> Self {
            Self::on(Arc::clone(&self.store))
        }

        fn on(store: Arc<tempfile::TempDir>) -> Self {
            let folder = tempfile::tempdir().unwrap();
            let root = AbsolutePathBuf::new(folder.path().into()).unwrap();
            let cache = Self::open_cache(&store, "v1", &root);
            let output_config = ResolvedGlobConfig {
                includes_auto: true,
                positive_globs: [].into(),
                negative_globs: [].into(),
            };
            Self { _folder: folder, root, store, cache, output_config }
        }

        /// The cache of the workspace at `root` whose results are in the
        /// folder `results` of `store`. The worktree records are in one
        /// folder of the store, whatever the results' folder.
        fn open_cache(
            store: &tempfile::TempDir,
            results: &str,
            root: &AbsolutePath,
        ) -> ExecutionCache {
            let store = AbsolutePathBuf::new(store.path().into()).unwrap();
            let options = CacheOptions {
                dir: store.join(results),
                records_dir: store.join(location::WORKTREE_RECORDS_DIR),
                workspace_root: Arc::from(root),
                envs: Arc::default(),
                repository: None,
                project: None,
                no_backoff: false,
            };
            ExecutionCache::open(options, TlsConfig::default).unwrap()
        }

        /// Open the cache again with the results of another folder, which
        /// holds none yet: as after `vp cache clean`, and as a `vp` with
        /// another cache version does.
        fn start_new_results(&mut self) {
            self.cache = Self::open_cache(&self.store, "v2", &self.root);
        }

        /// Write `content` to `path`, making its folders. Each write gets
        /// a modification time of its own, so a file that is written again
        /// with content of the same length differs from what it was,
        /// whatever the resolution of the file system's clock.
        fn write(&self, path: &str, content: &str) {
            static WRITES: AtomicU64 = AtomicU64::new(0);
            let path = self.root.join(path);
            std::fs::create_dir_all(path.parent().unwrap()).unwrap();
            std::fs::write(&path, content).unwrap();
            let seconds = 1_000_000_000 + WRITES.fetch_add(1, Ordering::Relaxed);
            let file = std::fs::File::options().write(true).open(&path).unwrap();
            file.set_modified(UNIX_EPOCH + Duration::from_secs(seconds)).unwrap();
        }

        /// The names of the files and folders in `dir`, sorted.
        fn files(&self, dir: &str) -> Vec<Str> {
            let mut files: Vec<Str> = std::fs::read_dir(self.root.join(dir))
                .unwrap()
                .map(|entry| Str::from(entry.unwrap().file_name().to_str().unwrap()))
                .collect();
            files.sort_unstable();
            files
        }

        /// A run of `config` under `task`: `tool` stands for the task's
        /// process, which writes the files `written` and lists the folders
        /// `listed`. Returns what the cache recorded of it.
        fn finish_run(
            &self,
            task: &[u8],
            config: &Digest,
            tool: impl FnOnce(),
            (written, listed): (&[&str], &[&str]),
            failed: bool,
        ) -> RecordedRun {
            let set = |paths: &[&str]| -> rustc_hash::FxHashSet<RelativePathBuf> {
                paths.iter().map(|path| RelativePathBuf::new(*path).unwrap()).collect()
            };
            let before = self.cache.intact_outputs_of(task, Some(config), &self.root);
            tool();
            let (written, listed, read) = (set(written), set(listed), set(&[]));
            let run = FinishedRun {
                tracked: Some((&written, &read)),
                failed,
                listed: Some(&listed),
                ..FinishedRun::default()
            };
            let filter = OutputFilter::new(&self.output_config).unwrap();
            self.cache.record_run(task, config, &filter, &run, &before, &self.root)
        }

        /// A successful run of `config` under `task` that tracking recorded
        /// in full, as of a task with inferred outputs: `tool` writes the
        /// files `written`, of which it also read `read_written`, and
        /// reads the files `read` without writing them. The file system
        /// gives no creation time. Returns the run's result.
        fn tracked_run(
            &self,
            task: &[u8],
            config: &Digest,
            tool: impl FnOnce(),
            written: &[&str],
            read_written: &[&str],
            read: &[&str],
        ) -> Stored {
            let set = |paths: &[&str]| -> rustc_hash::FxHashSet<RelativePathBuf> {
                paths.iter().map(|path| RelativePathBuf::new(*path).unwrap()).collect()
            };
            let before = self.cache.intact_outputs_of(task, Some(config), &self.root);
            tool();
            let (written, read_written, read) = (set(written), set(read_written), set(read));
            let read_only = |path: &RelativePathBuf| read.contains(path);
            let tracked = Tracked {
                read_written: &read_written,
                read_only: &read_only,
                rename_targets: &rustc_hash::FxHashSet::default(),
                reference: None,
            };
            let run = FinishedRun {
                tracked: Some((&written, &read_written)),
                accesses: Accesses::Recorded(tracked),
                listed: Some(&rustc_hash::FxHashSet::default()),
                ..FinishedRun::default()
            };
            let filter = OutputFilter::new(&self.output_config).unwrap();
            let recorded = self.cache.record_run(task, config, &filter, &run, &before, &self.root);
            // The archive takes the files the run wrote, the files its
            // configuration owns that the run used, and for a whole result
            // the state that the run only read.
            let mut stored = Stored::of(&recorded);
            let classified = recorded.classified.unwrap();
            let used = |path: &RelativePathBuf| read.contains(path) || read_written.contains(path);
            stored.archived = recorded.owned.carried(Some(&classified), used).cloned().collect();
            let read_only = classified.read_only.iter().filter(|_| classified.whole);
            let mut archived: BTreeSet<RelativePathBuf> =
                stored.archived.into_iter().chain(written).chain(read_only.cloned()).collect();
            archived.retain(|path| self.root.join(path.as_str()).as_path().exists());
            stored.state = classified
                .state
                .iter()
                .map(|path| {
                    let file = StateFile { hash: Some(0), archived: archived.contains(path) };
                    (path.clone(), file)
                })
                .collect();
            stored.archived = archived.into_iter().collect();
            stored.bound = !classified.whole;
            stored
        }

        /// The record of `config`, as the store has it.
        fn record(&self, config: &Digest) -> OwnedOutputs {
            self.cache.owned_outputs(config)
        }

        /// Forget every record of the worktree's configurations, as
        /// cleaning the cache does.
        fn forget(&self, task: &[u8], configs: &[Digest]) {
            for config in configs {
                self.cache.save_owned_outputs(task, config, &OwnedOutputs::default());
            }
        }

        /// A successful run, as [`Self::finish_run`], that lists no
        /// folder. Returns its result.
        fn run(
            &self,
            task: &[u8],
            config: &Digest,
            tool: impl FnOnce(),
            written: &[&str],
        ) -> Stored {
            self.run_listing(task, config, tool, written, &[])
        }

        /// A successful run, as [`Self::finish_run`]. Returns its result.
        fn run_listing(
            &self,
            task: &[u8],
            config: &Digest,
            tool: impl FnOnce(),
            written: &[&str],
            listed: &[&str],
        ) -> Stored {
            Stored::of(&self.finish_run(task, config, tool, (written, listed), false))
        }

        /// The folder that keeps a lookup of `config` under `task` from
        /// taking `result`, if one does.
        fn refused(&self, task: &[u8], config: &Digest, result: &Stored) -> Option<Str> {
            let intact = self.cache.intact_outputs_of(task, Some(config), &self.root);
            let filter = OutputFilter::new(&self.output_config).unwrap();
            let records: Vec<&OwnedOutputs> = intact.recorded(config).collect();
            let folder =
                owned::unsettled_folder(&records, &filter, result.says(), || &result.archived);
            folder.map(|folder| Str::from(folder.as_str()))
        }

        /// A hit of `result` as `config` under `task`: the lookup takes
        /// it, and the restore writes each file of its archive with the
        /// file's path as its content.
        fn hit(&self, task: &[u8], config: &Digest, result: &Stored) {
            if !result.bound {
                assert_eq!(self.refused(task, config, result), None);
            }
            let filter = OutputFilter::new(&self.output_config).unwrap();
            let restoring = self
                .cache
                .begin_restore(task, config, &filter, &result.archived, result.says(), &self.root)
                .unwrap();
            for path in &result.archived {
                self.write(path.as_str(), path.as_str());
            }
            self.cache.finish_restore(task, config, restoring, &self.root);
        }
    }

    /// The result of a run, as far as its outputs go: the files its archive
    /// holds, the files its run left in place, what its run did to the
    /// recorded files it found, the files that carried state into its run,
    /// and whether it is bound to its tree.
    struct Stored {
        archived: Vec<RelativePathBuf>,
        left_in_place: BTreeMap<RelativePathBuf, u64>,
        told: Told,
        state: BTreeMap<RelativePathBuf, StateFile>,
        bound: bool,
    }

    impl Stored {
        /// The result of a successful run that the cache recorded as `run`.
        fn of(run: &RecordedRun) -> Self {
            Self {
                archived: run.owned.archived().cloned().collect(),
                left_in_place: run.owned.left_in_place().map(|path| (path.clone(), 0)).collect(),
                told: run.told.clone(),
                state: BTreeMap::new(),
                bound: false,
            }
        }

        /// A result from elsewhere, as a remote one: its archive holds
        /// `archived`, and its run met no recorded file.
        fn holding(archived: &[&str]) -> Self {
            Self {
                archived: archived
                    .iter()
                    .map(|path| RelativePathBuf::new(*path).unwrap())
                    .collect(),
                left_in_place: BTreeMap::new(),
                told: Told::default(),
                state: BTreeMap::new(),
                bound: false,
            }
        }

        /// The result, naming `state` as the state files that its archive
        /// holds.
        fn with_state(self, state: &[&str]) -> Self {
            let file = StateFile { hash: Some(0), archived: true };
            let state =
                state.iter().map(|path| (RelativePathBuf::new(*path).unwrap(), file)).collect();
            Self { state, ..self }
        }

        /// The result, naming `left_in_place` as the files its run left in
        /// place.
        fn leaving(self, left_in_place: &[&str]) -> Self {
            let left_in_place = left_in_place
                .iter()
                .map(|path| (RelativePathBuf::new(*path).unwrap(), 0))
                .collect();
            Self { left_in_place, ..self }
        }

        fn says(&self) -> RestoredResult<'_> {
            RestoredResult {
                is_input: &|_| false,
                left_in_place: &self.left_in_place,
                told: &self.told,
                state: &self.state,
                bound: self.bound,
            }
        }

        /// The result, as of a run that emptied `folder`.
        fn cleaning(mut self, folder: &str) -> Self {
            self.told.emptied.insert(RelativePathBuf::new(folder).unwrap());
            self
        }

        /// The paths of the archive's files.
        fn files(&self) -> Vec<&str> {
            self.archived.iter().map(|path| path.as_str()).collect()
        }

        /// Whether the run emptied `folder`.
        fn emptied(&self, folder: &str) -> bool {
            self.told.emptied.contains(&RelativePathBuf::new(folder).unwrap())
        }

        /// What the run did to the file `path`.
        fn fate(&self, path: &str) -> Option<Fate> {
            self.told.files.get(&RelativePathBuf::new(path).unwrap()).copied()
        }
    }

    const MODE_A: Digest = Digest::from_array([0xa0; Digest::LEN]);
    const MODE_B: Digest = Digest::from_array([0xb0; Digest::LEN]);
    const MODE_C: Digest = Digest::from_array([0xc0; Digest::LEN]);

    /// A build of `mode` that empties `out` first, as a tool does whose
    /// modes share one output folder, with the files it writes.
    fn build_mode<'a>(tree: &'a Worktree, mode: &'a str) -> (impl FnOnce() + 'a, [Str; 2]) {
        let tool = move || {
            let _ = std::fs::remove_dir_all(tree.root.join("out"));
            tree.write(&vt_str::format!("out/{mode}.txt"), mode);
            tree.write("out/index.txt", &vt_str::format!("index of {mode}"));
        };
        (tool, [vt_str::format!("out/{mode}.txt"), Str::from("out/index.txt")])
    }

    /// Run [`build_mode`] as `config` under the task `b"build"`. The tool
    /// lists `out` to empty it.
    fn run_mode(tree: &Worktree, config: &Digest, mode: &str) -> Stored {
        let (tool, written) = build_mode(tree, mode);
        tree.run_listing(b"build", config, tool, &written.each_ref().map(Str::as_str), &["out"])
    }

    /// A build of `mode` that writes its files into `out` next to what is
    /// there, as the tool of [`build_mode`] does once it is told to keep
    /// the folder.
    fn run_mode_beside(tree: &Worktree, config: &Digest, mode: &str) -> Stored {
        let written = [vt_str::format!("out/{mode}.txt"), Str::from("out/index.txt")];
        let tool = || {
            tree.write(&written[0], mode);
            tree.write("out/index.txt", &vt_str::format!("index of {mode}"));
        };
        tree.run(b"build", config, tool, &written.each_ref().map(Str::as_str))
    }

    /// Two tasks with one command are one configuration: a run of one
    /// carries the output that a run of the other wrote. Another
    /// configuration of the task carries none of them.
    #[test]
    fn a_run_carries_the_files_of_its_configuration_under_any_task() {
        let tree = Worktree::new();
        let build = || {
            tree.write("dist/a.js", "a");
            tree.write("dist/b.js", "b");
        };
        let result = tree.run(b"build", &MODE_A, build, &["dist/a.js", "dist/b.js"]);
        assert_eq!(result.files(), ["dist/a.js", "dist/b.js"]);

        // The other task's run rewrites `b.js` alone.
        let rebuild = || tree.write("dist/b.js", "b, again");
        let result = tree.run(b"rebuild", &MODE_A, rebuild, &["dist/b.js"]);
        assert_eq!(result.files(), ["dist/a.js", "dist/b.js"]);

        // The task's command changes to one that writes nothing.
        let result = tree.run(b"build", &MODE_B, || {}, &[]);
        assert!(result.files().is_empty());
        // The old command's files are still its configuration's.
        let result = tree.run(b"build", &MODE_A, || {}, &[]);
        assert_eq!(result.files(), ["dist/a.js", "dist/b.js"]);
    }

    /// Two modes build into one folder, which each run empties. The run of
    /// mode B removed the files of mode A, and its result says so: a hit of
    /// it removes what mode A left directly there. The first run of mode A
    /// met no file of mode B, so its result is refused next to one, and the
    /// run that follows tells what mode A does.
    #[test]
    fn a_hit_removes_a_siblings_files_from_a_folder_its_run_cleaned() {
        let tree = Worktree::new();
        let first_a = run_mode(&tree, &MODE_A, "a");
        assert!(!first_a.emptied("out"));
        // A configuration that ran under another task alone is no sibling
        // of mode A under this one: a lookup of mode A's result has nothing
        // to ask about its file.
        let other = || tree.write("out/other.txt", "other");
        tree.run(b"other", &MODE_C, other, &["out/other.txt"]);
        tree.hit(b"build", &MODE_A, &first_a);
        assert_eq!(tree.files("out"), ["a.txt", "index.txt", "other.txt"]);

        let b = run_mode(&tree, &MODE_B, "b");
        assert!(b.emptied("out"));
        assert_eq!(tree.files("out"), ["b.txt", "index.txt"]);

        // The first result of mode A doesn't tell what a run does to
        // `out/b.txt`, so the task runs.
        assert_eq!(tree.refused(b"build", &MODE_A, &first_a).as_deref(), Some("out"));
        let a = run_mode(&tree, &MODE_A, "a");
        assert!(a.emptied("out"));

        tree.hit(b"build", &MODE_B, &b);
        assert_eq!(tree.files("out"), ["b.txt", "index.txt"]);
        tree.hit(b"build", &MODE_A, &a);
        assert_eq!(tree.files("out"), ["a.txt", "index.txt"]);
    }

    /// Three modes empty one folder. Each result whose run met another
    /// mode's files cleans the folder: a hit of any of them removes what
    /// another left.
    #[test]
    fn a_hit_of_any_mode_that_emptied_a_folder_removes_the_others_files() {
        let tree = Worktree::new();
        let first_a = run_mode(&tree, &MODE_A, "a");
        let b = run_mode(&tree, &MODE_B, "b");
        let c = run_mode(&tree, &MODE_C, "c");
        assert_eq!(tree.files("out"), ["c.txt", "index.txt"]);
        assert_eq!(tree.refused(b"build", &MODE_A, &first_a).as_deref(), Some("out"));
        let a = run_mode(&tree, &MODE_A, "a");

        tree.hit(b"build", &MODE_C, &c);
        assert_eq!(tree.files("out"), ["c.txt", "index.txt"]);
        tree.hit(b"build", &MODE_A, &a);
        assert_eq!(tree.files("out"), ["a.txt", "index.txt"]);
        tree.hit(b"build", &MODE_B, &b);
        assert_eq!(tree.files("out"), ["b.txt", "index.txt"]);
    }

    /// The server's build writes two files into `site`. The client's build
    /// removes one of them by name and leaves the other, and its result
    /// names both: a hit of it removes the first and keeps the second. The
    /// server's first run met no file of the client. Its next one leaves
    /// the client's file, so its result names that file as left, and a hit
    /// of it keeps the file.
    #[test]
    fn a_hit_does_to_each_file_what_its_run_did() {
        let tree = Worktree::new();
        let (server, client) = (&MODE_A, &MODE_B);
        let build_server = || {
            tree.write("site/stats.txt", "stats");
            tree.write("site/robots.txt", "robots");
        };
        let server_files = ["site/stats.txt", "site/robots.txt"];
        let first_server = tree.run(b"build", server, build_server, &server_files);
        let build_client = || {
            std::fs::remove_file(tree.root.join("site/stats.txt")).unwrap();
            tree.write("site/client.txt", "client");
        };
        let client_result = tree.run(b"build", client, build_client, &["site/client.txt"]);
        assert!(!client_result.emptied("site"));
        assert_eq!(client_result.fate("site/stats.txt"), Some(Fate::Removed));
        assert_eq!(client_result.fate("site/robots.txt"), Some(Fate::Left));

        tree.hit(b"build", client, &client_result);
        assert_eq!(tree.files("site"), ["client.txt", "robots.txt"]);
        assert_eq!(tree.refused(b"build", server, &first_server).as_deref(), Some("site"));
        let server_result = tree.run(b"build", server, build_server, &server_files);
        assert_eq!(server_result.fate("site/client.txt"), Some(Fate::Left));
        tree.hit(b"build", server, &server_result);
        assert_eq!(tree.files("site"), ["client.txt", "robots.txt", "stats.txt"]);
        // The client's build removes `stats.txt` again, and so does a hit
        // of its result.
        tree.hit(b"build", client, &client_result);
        assert_eq!(tree.files("site"), ["client.txt", "robots.txt"]);
    }

    /// Whether a tool empties its output folder can depend on an input,
    /// such as an option in a config file. Mode B has a result from a run
    /// that emptied `out` and one from a run that wrote next to the files
    /// of mode A. A hit does what the run of its own result did, whichever
    /// of the two ran last.
    #[test]
    fn a_hit_goes_by_what_the_run_of_its_result_did() {
        let tree = Worktree::new();
        let both = ["a.txt", "b.txt", "index.txt"];
        run_mode(&tree, &MODE_A, "a");
        let cleaning = run_mode(&tree, &MODE_B, "b");
        let a = run_mode(&tree, &MODE_A, "a");
        let beside = run_mode_beside(&tree, &MODE_B, "b");
        assert!(cleaning.emptied("out"));
        assert_eq!(beside.fate("out/a.txt"), Some(Fate::Left));
        assert_eq!(tree.files("out"), both);

        tree.hit(b"build", &MODE_B, &cleaning);
        assert_eq!(tree.files("out"), ["b.txt", "index.txt"]);
        tree.hit(b"build", &MODE_A, &a);
        assert_eq!(tree.files("out"), ["a.txt", "index.txt"]);
        tree.hit(b"build", &MODE_B, &beside);
        assert_eq!(tree.files("out"), both);
        // The run that emptied the folder is the earlier one of the two.
        tree.hit(b"build", &MODE_B, &cleaning);
        assert_eq!(tree.files("out"), ["b.txt", "index.txt"]);
    }

    /// A run of mode B that writes every file of mode A again tells
    /// nothing about the folder. Its archive holds each of those files, so
    /// a hit of its result overwrites them, and no lookup refuses it over
    /// them.
    #[test]
    fn a_run_that_rewrote_every_file_of_a_sibling_needs_no_evidence() {
        let tree = Worktree::new();
        let a = run_mode(&tree, &MODE_A, "a");
        let over = || {
            tree.write("out/a.txt", "over");
            tree.write("out/index.txt", "over");
        };
        let b = tree.run(b"build", &MODE_B, over, &["out/a.txt", "out/index.txt"]);
        assert!(!b.emptied("out"));

        // Mode A's result has no file of mode B to ask about: mode B owns
        // the two paths of its archive.
        tree.hit(b"build", &MODE_A, &a);
        tree.hit(b"build", &MODE_B, &b);
        assert_eq!(tree.files("out"), ["a.txt", "index.txt"]);
    }

    /// The server builds into `dist/server`, and two client modes each
    /// empty `dist/client`. The server's first run met no file of the
    /// client, so a lookup refuses its result next to one, though its
    /// archive puts no file into `dist/client`: nothing tells whether the
    /// server's build leaves that folder. The run that follows does, and so
    /// does a hit of its result.
    #[test]
    fn a_result_is_refused_over_a_file_in_a_folder_its_archive_puts_no_file_into() {
        let tree = Worktree::new();
        let (server, dev, prod) = (&MODE_A, &MODE_B, &MODE_C);
        let build_server = || tree.write("dist/server/server.txt", "server");
        let server_files = ["dist/server/server.txt"];
        let first_server = tree.run(b"build", server, build_server, &server_files);
        let build_client = |mode: &'static str| {
            let tree = &tree;
            move || {
                let _ = std::fs::remove_dir_all(tree.root.join("dist/client"));
                tree.write(&vt_str::format!("dist/client/{mode}.txt"), mode);
            }
        };
        let listed = ["dist/client"];
        tree.run_listing(b"build", dev, build_client("dev"), &["dist/client/dev.txt"], &listed);
        let prod_result = tree.run_listing(
            b"build",
            prod,
            build_client("prod"),
            &["dist/client/prod.txt"],
            &listed,
        );
        assert!(prod_result.emptied("dist/client"));
        assert_eq!(prod_result.fate("dist/server/server.txt"), Some(Fate::Left));

        assert_eq!(tree.refused(b"build", server, &first_server).as_deref(), Some("dist/client"));
        let server_result = tree.run(b"build", server, build_server, &server_files);
        assert_eq!(server_result.fate("dist/client/prod.txt"), Some(Fate::Left));
        tree.hit(b"build", server, &server_result);
        assert_eq!(tree.files("dist/client"), ["prod.txt"]);
        assert_eq!(tree.files("dist/server"), ["server.txt"]);
    }

    /// A result carries what its run did, so a hit of it does the same in
    /// a worktree that never ran the task, on the same store or another.
    #[test]
    fn a_result_tells_another_worktree_what_its_run_did() {
        let first = Worktree::new();
        let a = run_mode(&first, &MODE_A, "a");
        let b = run_mode(&first, &MODE_B, "b");

        for other in [first.second(), Worktree::new()] {
            other.hit(b"build", &MODE_A, &a);
            other.hit(b"build", &MODE_B, &b);
            assert_eq!(other.files("out"), ["b.txt", "index.txt"]);
        }
        // The first worktree keeps its own files.
        assert_eq!(first.files("out"), ["b.txt", "index.txt"]);
    }

    /// A tree is copied with its outputs, so the store knows none of them.
    /// A hit there takes them into the record: the archive of the next
    /// incremental run holds the output the run skipped, and no hit removes
    /// a file that was there before.
    #[test]
    fn a_hit_adopts_the_outputs_that_were_there() {
        let tree = Worktree::new();
        tree.write("dist/a.js", "copied");
        tree.write("dist/b.js", "copied");
        tree.write("dist/notes.txt", "by hand");
        tree.hit(b"build", &MODE_A, &Stored::holding(&["dist/a.js", "dist/b.js"]));

        let rebuild = || tree.write("dist/b.js", "built");
        let built = tree.run(b"build", &MODE_A, rebuild, &["dist/b.js"]);
        assert_eq!(built.files(), ["dist/a.js", "dist/b.js"]);

        // A result without them tells nothing about `b.js`, which the run
        // made: a lookup refuses it. A hit of one whose run cleaned `dist`
        // removes `b.js`, and keeps `a.js`, which was there.
        let empty = Stored::holding(&[]);
        assert_eq!(tree.refused(b"build", &MODE_A, &empty).as_deref(), Some("dist"));
        tree.hit(b"build", &MODE_A, &empty.cleaning("dist"));
        assert_eq!(tree.files("dist"), ["a.js", "notes.txt"]);
    }

    /// Two targets write into one folder, and both write one common file.
    /// Neither run removes a file: a hit of one keeps the other's file.
    #[test]
    fn a_hit_keeps_a_siblings_files_where_its_run_removed_none() {
        let tree = Worktree::new();
        let build = |target: &'static str| {
            let tree = &tree;
            move || {
                tree.write(&vt_str::format!("flat/{target}.txt"), target);
                tree.write("flat/common.txt", &vt_str::format!("common of {target}"));
            }
        };
        tree.run(b"build", &MODE_A, build("a"), &["flat/a.txt", "flat/common.txt"]);
        tree.run(b"build", &MODE_B, build("b"), &["flat/b.txt", "flat/common.txt"]);
        let a = tree.run(b"build", &MODE_A, build("a"), &["flat/a.txt", "flat/common.txt"]);
        assert_eq!(a.fate("flat/b.txt"), Some(Fate::Left));

        tree.hit(b"build", &MODE_A, &a);
        assert_eq!(tree.files("flat"), ["a.txt", "b.txt", "common.txt"]);
        // Mode A owns the common file. A result of it without the file
        // goes by what its run did. This one's run wrote the file, which
        // tells nothing, so a lookup refuses the result. One that names the
        // file as removed removes it.
        let without = Stored { archived: a.archived[..1].to_vec(), ..a };
        assert_eq!(tree.refused(b"build", &MODE_A, &without).as_deref(), Some("flat"));
        let named = [("flat/b.txt", Fate::Left), ("flat/common.txt", Fate::Removed)];
        let files = named.map(|(path, fate)| (RelativePathBuf::new(path).unwrap(), fate));
        let told = Told { emptied: BTreeSet::new(), files: files.into() };
        tree.hit(b"build", &MODE_A, &Stored { told, ..without });
        assert_eq!(tree.files("flat"), ["a.txt", "b.txt"]);
    }

    /// A compiler writes `a.js` and `b.js`, then fails. Its next run writes
    /// `b.js` alone. The result of that run names `a.js` as left in place,
    /// and so does the result of each successful run after a hit of it: the
    /// hit leaves the file, and the record keeps the entry it had.
    #[test]
    fn a_hit_keeps_what_its_result_left_in_place_for_the_next_result() {
        const BOTH: [&str; 2] = ["dist/a.js", "dist/b.js"];
        let tree = Worktree::new();
        let left_in_place = |result: &Stored| -> Vec<Str> {
            result.left_in_place.keys().map(|path| Str::from(path.as_str())).collect()
        };
        let emit = |files: &'static [&'static str]| {
            let tree = &tree;
            move || files.iter().for_each(|path| tree.write(path, "emitted"))
        };
        tree.finish_run(b"build", &MODE_A, emit(&BOTH), (&BOTH, &[]), true);
        let built = tree.run(b"build", &MODE_A, emit(&["dist/b.js"]), &["dist/b.js"]);
        assert_eq!(left_in_place(&built), ["dist/a.js"]);

        tree.hit(b"build", &MODE_A, &built);
        assert_eq!(tree.files("dist"), ["a.js", "b.js"]);
        let rebuilt = tree.run(b"build", &MODE_A, || {}, &[]);
        assert_eq!(left_in_place(&rebuilt), ["dist/a.js"]);

        // A result that doesn't name the file tells nothing about it, so a
        // lookup refuses it. A hit of one whose run cleaned the folder
        // removes the file, as it removes any recorded file.
        let unnamed = Stored::holding(&["dist/b.js"]);
        assert_eq!(tree.refused(b"build", &MODE_A, &unnamed).as_deref(), Some("dist"));
        tree.hit(b"build", &MODE_A, &unnamed.cleaning("dist"));
        assert_eq!(tree.files("dist"), ["b.js"]);
    }

    /// A tree whose record never held the file that a result names as left
    /// in place, as a copy of the tree the result comes from. The hit
    /// checked the file and nothing more: the record doesn't take it, the
    /// next result doesn't name it, and a hit of a result without it leaves
    /// it where it is.
    #[test]
    fn a_hit_never_owns_a_file_it_only_checked() {
        let copy = Worktree::new();
        copy.write("dist/a.js", "emitted");
        copy.write("dist/b.js", "emitted");
        let naming = Stored::holding(&["dist/b.js"]).leaving(&["dist/a.js"]);
        copy.hit(b"build", &MODE_A, &naming);
        let rebuild = || copy.write("dist/b.js", "built");
        let next = copy.run(b"build", &MODE_A, rebuild, &["dist/b.js"]);
        assert_eq!(next.files(), ["dist/b.js"]);
        assert!(next.left_in_place.is_empty());

        copy.hit(b"build", &MODE_A, &naming);
        copy.hit(b"build", &MODE_A, &Stored::holding(&["dist/b.js"]));
        assert_eq!(copy.files("dist"), ["a.js", "b.js"]);
        // A hit of a sibling's result whose run cleaned the folder removes
        // the file that mode A built, and leaves the checked one too.
        let cleaning = Stored::holding(&["dist/c.js"]).cleaning("dist");
        copy.hit(b"build", &MODE_B, &cleaning);
        assert_eq!(copy.files("dist"), ["a.js", "c.js"]);
    }

    /// The file an incremental compiler keeps its state in.
    const INFO: &str = "tsconfig.tsbuildinfo";

    /// The outputs of a full build by the compiler of [`compile`].
    const COMPILED: [&str; 3] = ["dist/a.js", "dist/b.js", INFO];

    /// A run of an incremental compiler as `config` under the task
    /// `b"build"`: it reads its build info, then writes the outputs
    /// `rewritten` and the build info in place.
    fn compile(tree: &Worktree, config: &Digest, rewritten: &[&str]) -> Stored {
        let written: Vec<&str> = rewritten.iter().copied().chain([INFO]).collect();
        let tool = || {
            for path in &written {
                tree.write(path, "compiled");
            }
        };
        tree.tracked_run(b"build", config, tool, &written, &[INFO], &[])
    }

    /// A hit of the result of a full build: it leaves the outputs with the
    /// build info they go with.
    fn restore_full_build(tree: &Worktree, config: &Digest) {
        tree.hit(b"build", config, &Stored::holding(&COMPILED).with_state(&[INFO]));
    }

    fn paths(record: &OwnedOutputs) -> Vec<&str> {
        record.paths().map(|path| path.as_str()).collect()
    }

    /// The state files of `result`, each with whether its archive holds it.
    fn state_files(result: &Stored) -> Vec<(&str, bool)> {
        result.state.iter().map(|(path, file)| (path.as_str(), file.archived)).collect()
    }

    /// An incremental run that starts from the complete outputs of its
    /// configuration, with the build info as the cache left it, has a whole
    /// result: the archive holds the outputs the run skipped. So has the
    /// next one.
    #[test]
    fn an_incremental_run_from_a_whole_record_has_a_whole_result() {
        let tree = Worktree::new();
        restore_full_build(&tree, &MODE_A);
        assert!(tree.record(&MODE_A).is_whole());

        let result = compile(&tree, &MODE_A, &["dist/b.js"]);
        assert!(!result.bound);
        assert_eq!(result.files(), COMPILED);
        assert_eq!(state_files(&result), [(INFO, true)]);
        let record = tree.record(&MODE_A);
        assert!(record.is_whole());
        assert_eq!(paths(&record), COMPILED);
        assert_eq!(record.carried_state().map(|path| path.as_str()).collect::<Vec<_>>(), [INFO]);

        let next = compile(&tree, &MODE_A, &["dist/a.js"]);
        assert!(!next.bound);
        assert_eq!(next.files(), COMPILED);
    }

    /// The worktree records outlive the results. After `vp cache clean`, and
    /// under a `vp` with another cache version, the cache has no result and
    /// still knows which outputs the build info goes with: the next
    /// incremental run starts from a whole record, and its result is whole.
    #[test]
    fn an_incremental_run_after_the_results_went_has_a_whole_result() {
        let mut tree = Worktree::new();
        restore_full_build(&tree, &MODE_A);
        tree.start_new_results();
        assert!(tree.record(&MODE_A).is_whole());

        let result = compile(&tree, &MODE_A, &["dist/b.js"]);
        assert!(!result.bound);
        assert_eq!(result.files(), COMPILED);
        assert!(tree.record(&MODE_A).is_whole());
    }

    /// Once the records are gone too, as after `vp cache clean --all`, no
    /// record tells which outputs the build info goes with. The result of
    /// the next incremental run is bound to its tree, and its archive holds
    /// what the run wrote alone. The record it leaves isn't whole, so the
    /// result after it is bound too.
    #[test]
    fn an_incremental_run_that_no_record_vouches_for_is_bound() {
        let tree = Worktree::new();
        restore_full_build(&tree, &MODE_A);
        tree.forget(b"build", &[MODE_A]);

        let result = compile(&tree, &MODE_A, &["dist/b.js"]);
        assert!(result.bound);
        assert_eq!(result.files(), ["dist/b.js", INFO]);
        assert_eq!(state_files(&result), [(INFO, true)]);
        let record = tree.record(&MODE_A);
        assert!(!record.is_whole());
        // The run read and wrote the build info, which no record held: it
        // is listed as state, and isn't owned.
        assert_eq!(paths(&record), ["dist/b.js"]);
        assert_eq!(record.carried_state().map(|path| path.as_str()).collect::<Vec<_>>(), [INFO]);

        let next = compile(&tree, &MODE_A, &["dist/a.js"]);
        assert!(next.bound);
        assert_eq!(next.files(), ["dist/a.js", "dist/b.js", INFO]);
    }

    /// Output globs next to the inferred outputs don't make a result whole.
    /// They match the files that are in the tree, and nothing tells that
    /// the build info describes those files alone. Once the store is
    /// cleaned, the result of an incremental run of such a task is bound
    /// like any other, and its archive holds what the run wrote.
    #[test]
    fn output_globs_next_to_inferred_outputs_leave_an_unvouched_result_bound() {
        let mut tree = Worktree::new();
        tree.output_config.positive_globs = [Str::from("dist/**")].into();
        restore_full_build(&tree, &MODE_A);
        tree.forget(b"build", &[MODE_A]);

        let result = compile(&tree, &MODE_A, &["dist/b.js"]);
        assert!(result.bound);
        assert_eq!(result.files(), ["dist/b.js", INFO]);
        assert!(!tree.record(&MODE_A).is_whole());
    }

    /// Another command rewrites the build info between two runs. The record
    /// no longer tells what the compiler starts from, so the result is
    /// bound.
    #[test]
    fn a_state_file_that_changed_between_runs_binds_the_next_result() {
        let tree = Worktree::new();
        restore_full_build(&tree, &MODE_A);
        tree.write(INFO, "another command's");

        let result = compile(&tree, &MODE_A, &["dist/b.js"]);
        assert!(result.bound);
        assert!(!tree.record(&MODE_A).is_whole());

        // An output that changed does the same: the compiler may skip it,
        // and the archive doesn't take a file that isn't as recorded.
        let tree = Worktree::new();
        restore_full_build(&tree, &MODE_A);
        tree.write("dist/a.js", "by hand");
        let result = compile(&tree, &MODE_A, &["dist/b.js"]);
        assert!(result.bound);
        assert_eq!(result.files(), ["dist/b.js", INFO]);
    }

    /// A sibling's record vouches for the build info too, if the run wrote
    /// every output of the sibling again: the archive takes no file of
    /// another configuration.
    #[test]
    fn a_siblings_whole_record_vouches_for_a_state_file() {
        let tree = Worktree::new();
        restore_full_build(&tree, &MODE_A);
        let result = compile(&tree, &MODE_B, &["dist/a.js", "dist/b.js"]);
        assert!(!result.bound);
        assert_eq!(result.files(), COMPILED);

        let tree = Worktree::new();
        restore_full_build(&tree, &MODE_A);
        let result = compile(&tree, &MODE_B, &["dist/b.js"]);
        assert!(result.bound);
        assert_eq!(result.files(), ["dist/b.js", INFO]);
    }

    /// A hit of a result that is bound to its tree leaves the outputs its
    /// archive lacks, and the record isn't whole after it.
    #[test]
    fn a_hit_of_a_bound_result_leaves_the_outputs_its_archive_lacks() {
        let tree = Worktree::new();
        restore_full_build(&tree, &MODE_A);
        tree.forget(b"build", &[MODE_A]);
        compile(&tree, &MODE_A, &["dist/a.js"]);
        let bound = compile(&tree, &MODE_A, &["dist/b.js"]);
        assert!(bound.bound);
        assert_eq!(paths(&tree.record(&MODE_A)), ["dist/a.js", "dist/b.js"]);

        // A result whose archive holds `b.js` and the build info alone.
        let partial = Stored { archived: bound.archived[1..].to_vec(), ..bound };
        tree.hit(b"build", &MODE_A, &partial);
        assert_eq!(tree.files("dist"), ["a.js", "b.js"]);
        let record = tree.record(&MODE_A);
        assert_eq!(paths(&record), COMPILED);
        assert!(!record.is_whole());
        assert!(compile(&tree, &MODE_A, &["dist/b.js"]).bound);

        // A hit of a whole result makes the record whole again, and the
        // next incremental result with it.
        restore_full_build(&tree, &MODE_A);
        assert!(tree.record(&MODE_A).is_whole());
        assert!(!compile(&tree, &MODE_A, &["dist/b.js"]).bound);
    }

    /// A build info that wasn't there when the run started carried nothing
    /// into it: the run made it, and its result has no state file. A later
    /// build that finds nothing to do reads the build info without writing
    /// it. The file is known state by then, so the result names it, and its
    /// archive takes it though the configuration doesn't own it.
    #[test]
    fn a_run_that_only_reads_known_state_archives_it() {
        let tree = Worktree::new();
        restore_full_build(&tree, &MODE_A);
        std::fs::remove_file(tree.root.join(INFO)).unwrap();
        let full = compile(&tree, &MODE_A, &["dist/a.js", "dist/b.js"]);
        assert!(!full.bound);
        assert!(full.state.is_empty());
        let record = tree.record(&MODE_A);
        assert!(record.is_whole());
        assert_eq!(paths(&record), ["dist/a.js", "dist/b.js"]);
        assert_eq!(record.carried_state().count(), 0);

        let idle = tree.tracked_run(b"build", &MODE_A, || {}, &[], &[], &[INFO]);
        assert!(!idle.bound);
        assert_eq!(idle.files(), COMPILED);
        assert_eq!(state_files(&idle), [(INFO, true)]);
        assert_eq!(tree.record(&MODE_A).carried_state().count(), 1);

        // Without a record that lists the build info, a build that only
        // reads it tells nothing about state.
        tree.forget(b"build", &[MODE_A]);
        let unaware = tree.tracked_run(b"build", &MODE_A, || {}, &[], &[], &[INFO]);
        assert!(!unaware.bound);
        assert!(unaware.state.is_empty());
        assert!(unaware.files().is_empty());
    }

    /// The result of a run, as far as a lookup's state rule goes.
    fn result_naming(
        state: &[&str],
        inputs: &[&str],
        left_in_place: &[&str],
        bound: bool,
    ) -> CacheEntryValue {
        let rel = |path: &&str| RelativePathBuf::new(*path).unwrap();
        let file = StateFile { hash: Some(0), archived: false };
        CacheEntryValue {
            post_run_fingerprint: PostRunFingerprint::default(),
            std_outputs: Arc::new([]),
            duration: Duration::ZERO,
            globbed_inputs: inputs.iter().map(|path| (rel(path), 0)).collect(),
            output_archive: None,
            left_in_place: left_in_place.iter().map(|path| (rel(path), 0)).collect(),
            told: Told::default(),
            state: state.iter().map(|path| (rel(path), file)).collect(),
            bound,
            origin: Origin::unknown(),
        }
    }

    /// A stored result keeps its state files, and whether it is bound to the
    /// tree of its run.
    #[test]
    fn a_stored_result_keeps_its_state_files() {
        let mut value = result_naming(&[INFO, "other.info"], &[], &[], true);
        let other = RelativePathBuf::new("other.info").unwrap();
        value.state.insert(other, StateFile { hash: None, archived: true });
        let read: CacheEntryValue = deserialize_cache(&serialize_cache(&value).unwrap()).unwrap();
        assert_eq!(read.state, value.state);
        assert!(read.bound);

        let whole = result_naming(&[], &[], &[], false);
        let read: CacheEntryValue = deserialize_cache(&serialize_cache(&whole).unwrap()).unwrap();
        assert!(read.state.is_empty());
        assert!(!read.bound);
    }

    /// The archive of a result, with its files listed already.
    fn archive_of(files: &[&str]) -> ArchiveFiles {
        let files = files.iter().map(|path| RelativePathBuf::new(*path).unwrap()).collect();
        ArchiveFiles { archive: Archive::None, listed: OnceLock::from(Some(files)) }
    }

    /// A result stored before the cache saw the task keep state, like that
    /// of a build that found nothing to do right after the store was
    /// cleaned, knows nothing about the build info. A lookup refuses it
    /// next to a build info that a later run recorded as state.
    #[test]
    fn a_lookup_refuses_a_result_that_does_not_cover_the_state_in_the_tree() {
        let tree = Worktree::new();
        restore_full_build(&tree, &MODE_A);
        let record = tree.record(&MODE_A);
        let info = Some(RelativePathBuf::new(INFO).unwrap());
        let uncovered = |value: &CacheEntryValue, archive: &ArchiveFiles| {
            uncovered_state(&record, value, &tree.root, archive)
        };

        let unaware = result_naming(&[], &[], &[], false);
        assert_eq!(uncovered(&unaware, &archive_of(&[])), info);
        assert_eq!(uncovered(&unaware, &archive_of(&["dist/a.js"])), info);
        // A bound result is held to the same.
        assert_eq!(uncovered(&result_naming(&[], &[], &[], true), &archive_of(&[])), info);

        // The result accounts for the file as a state file, as an input, as
        // a file its run left in place, or as a file of its archive.
        assert_eq!(uncovered(&result_naming(&[INFO], &[], &[], false), &archive_of(&[])), None);
        assert_eq!(uncovered(&result_naming(&[], &[INFO], &[], false), &archive_of(&[])), None);
        assert_eq!(uncovered(&result_naming(&[], &[], &[INFO], false), &archive_of(&[])), None);
        assert_eq!(uncovered(&unaware, &archive_of(&[INFO])), None);

        // The archive is read only for a file that nothing else names.
        let unread = ArchiveFiles {
            archive: Archive::Stored(tree.root.join("missing")),
            listed: OnceLock::new(),
        };
        assert_eq!(uncovered(&result_naming(&[INFO], &[], &[], false), &unread), None);
        assert_eq!(unread.into_listed(), None);

        // A dry run doesn't download the archive of a remote result. A
        // check that needs its files gets none, and the archive tells that
        // the check asked. A result without an archive holds no file, which
        // is known.
        let mut remote = result_naming(&[], &[], &[], false);
        remote.output_archive = Some(Str::from("outputs"));
        let archive = ArchiveFiles::not_downloaded(&remote);
        assert_eq!(uncovered(&result_naming(&[INFO], &[], &[], false), &archive), None);
        assert!(!archive.asked_without_archive());
        assert_eq!(uncovered(&remote, &archive), info);
        assert!(archive.asked_without_archive());
        assert_eq!(archive.into_listed(), None);
        let none = ArchiveFiles::not_downloaded(&unaware);
        assert_eq!(uncovered(&unaware, &none), info);
        assert!(!none.asked_without_archive());

        // A state file that is gone needs no cover.
        std::fs::remove_file(tree.root.join(INFO)).unwrap();
        assert_eq!(uncovered(&unaware, &archive_of(&[])), None);
    }

    /// A build makes its build info, so the result of that build has no
    /// state file, and its archive holds the build info as an output. A
    /// result from before, of a build that found nothing to do and wrote
    /// nothing, knows nothing about the file: a lookup refuses it next to
    /// the build info, as it does next to one that carried state in. A hit
    /// of it would leave the build info with outputs it doesn't describe.
    #[test]
    fn a_state_file_that_a_run_made_keeps_a_result_without_it_out() {
        let tree = Worktree::new();
        // The harness has no creation times: a record that held the path,
        // with nothing there when the run starts, tells that the run made
        // the file.
        restore_full_build(&tree, &MODE_A);
        std::fs::remove_file(tree.root.join(INFO)).unwrap();
        let full = compile(&tree, &MODE_A, &["dist/a.js", "dist/b.js"]);
        assert!(full.state.is_empty());
        assert!(!full.bound);
        let record = tree.record(&MODE_A);
        assert_eq!(record.carried_state().count(), 0);
        assert_eq!(record.state_files().map(|path| path.as_str()).collect::<Vec<_>>(), [INFO]);
        let info = Some(RelativePathBuf::new(INFO).unwrap());
        let uncovered = |value: &CacheEntryValue, archive: &ArchiveFiles| {
            uncovered_state(&record, value, &tree.root, archive)
        };

        let empty = result_naming(&[], &[], &[], false);
        assert_eq!(uncovered(&empty, &archive_of(&[])), info);
        assert_eq!(uncovered(&empty, &archive_of(&["dist/a.js", "dist/b.js"])), info);
        // The result of the build that made the file holds it.
        assert_eq!(uncovered(&empty, &archive_of(&full.files())), None);
        // Once the file is gone, nothing is left to cover.
        std::fs::remove_file(tree.root.join(INFO)).unwrap();
        assert_eq!(uncovered(&empty, &archive_of(&[])), None);
    }

    /// Each mode of a tool writes one common file. Its entry stays in the
    /// record of the mode that wrote it last: the scan before a run drops
    /// it from the others, whose records are then no longer whole, and
    /// deletes a record that holds nothing. So a scan looks at a file once,
    /// however many modes wrote it.
    #[test]
    fn a_scan_drops_the_entries_of_files_that_are_no_longer_as_recorded() {
        let tree = Worktree::new();
        run_mode_beside(&tree, &MODE_A, "a");
        run_mode_beside(&tree, &MODE_B, "b");
        // Nothing scanned the records since mode b wrote the common file.
        assert_eq!(paths(&tree.record(&MODE_A)), ["out/a.txt", "out/index.txt"]);
        assert!(tree.record(&MODE_A).is_whole());

        run_mode_beside(&tree, &MODE_C, "c");
        assert_eq!(paths(&tree.record(&MODE_A)), ["out/a.txt"]);
        assert!(!tree.record(&MODE_A).is_whole());
        // Mode b's entry was as recorded when the run of mode c started.
        assert_eq!(paths(&tree.record(&MODE_B)), ["out/b.txt", "out/index.txt"]);
        assert_eq!(paths(&tree.record(&MODE_C)), ["out/c.txt", "out/index.txt"]);

        let index = tree.root.join("out/index.txt");
        let looked = owned::looks::at(&index);
        let scanned = tree.cache.intact_outputs_of(b"build", None, &tree.root);
        assert_eq!(owned::looks::at(&index) - looked, 1);
        assert_eq!(paths(&tree.record(&MODE_B)), ["out/b.txt"]);
        assert_eq!(scanned.records_of_task().len(), 3);

        // A mode whose files are all gone keeps no record.
        std::fs::remove_file(tree.root.join("out/a.txt")).unwrap();
        tree.cache.intact_outputs_of(b"build", None, &tree.root);
        assert!(tree.record(&MODE_A).is_empty());
        let recorded = task_outputs(&tree.cache.store, tree.cache.worktree.as_str(), b"build");
        let configs: Vec<Digest> = recorded.iter().map(|(config, _)| *config).collect();
        assert_eq!(configs, [MODE_B, MODE_C]);
    }

    /// A restore scans the records of the task's other configurations: it
    /// drops the entries of the files it removes, and of the files that
    /// changed.
    #[test]
    fn a_restore_drops_the_entries_of_the_files_it_removes() {
        let tree = Worktree::new();
        run_mode_beside(&tree, &MODE_B, "b");
        // Mode a empties the folder, so its result tells a hit to remove
        // the files of the other modes.
        let cleaning = run_mode(&tree, &MODE_A, "a");
        assert!(cleaning.emptied("out"));
        run_mode_beside(&tree, &MODE_B, "b");
        run_mode_beside(&tree, &MODE_C, "c");
        assert_eq!(paths(&tree.record(&MODE_B)), ["out/b.txt", "out/index.txt"]);

        tree.hit(b"build", &MODE_A, &cleaning);
        assert_eq!(tree.files("out"), ["a.txt", "index.txt"]);
        // Mode b's common file had changed, and the hit removed its other
        // file. Mode c keeps the entry of the common file until the next
        // scan finds that the hit wrote it.
        assert!(tree.record(&MODE_B).is_empty());
        assert_eq!(paths(&tree.record(&MODE_C)), ["out/index.txt"]);
        assert!(!tree.record(&MODE_C).is_whole());
        tree.cache.intact_outputs_of(b"build", None, &tree.root);
        assert!(tree.record(&MODE_C).is_empty());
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
