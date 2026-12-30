//! Post-run cache update: decide whether a finished spawn may be cached and,
//! if so, store its fingerprint, captured output, and output archive.

use std::{
    collections::BTreeMap,
    ffi::OsString,
    sync::Arc,
    time::{Duration, Instant, SystemTime},
};

use rayon::iter::{IntoParallelRefIterator as _, ParallelIterator as _};
use rustc_hash::FxHashSet;
use tokio_util::sync::CancellationToken;
use vt_glob::path::PathGlobSet;
use vt_path::{AbsolutePath, RelativePath, RelativePathBuf};
use vt_plan::cache_metadata::{CacheMetadata, EnvValueHash};
use vt_server::Reports;
use vt_str::Str;

#[cfg(fspy)]
use super::spawn::TrackedAccesses;
use super::{
    CacheState,
    file_version::FileVersion,
    fingerprint::{PathRead, PostRunFingerprint, TrackedEnvQuery},
    fingerprint_reader::FingerprintReader,
    glob,
    ignored_paths::relative_cache_root,
    pipe::StdOutput,
    rebuildable::Rebuildable,
};
use crate::{
    collections::HashMap,
    session::{
        cache::{CacheEntryValue, ExecutionCache, archive},
        event::{CacheErrorKind, CacheNotUpdatedReason, CacheUpdateOutcome, ExecutionError},
    },
};

/// Post-execution summary of what fspy observed for a single task. Fields are
/// cfg-agnostic so the decision logic below doesn't need `cfg(fspy)` — the
/// value is only ever `Some` when tracking happened (see [`observe_fspy`]).
struct TrackingOutcome {
    path_reads: HashMap<RelativePathBuf, PathRead>,
    /// Auto-output writes, `rebuildable`'s written files after output
    /// exclusions are applied. Empty when `output_config.includes_auto` is
    /// false.
    path_writes: FxHashSet<RelativePathBuf>,
    /// `rebuildable`'s empty folders after output exclusions are applied,
    /// archived as folders: all of them when `output_config.includes_auto`,
    /// otherwise those a positive output glob matches.
    empty_folders: FxHashSet<RelativePathBuf>,
    /// What the task can rebuild, from every write and mkdir fspy recorded
    /// before output exclusions and `ignoreOutput` paths are applied.
    rebuildable: Rebuildable,
}

type TrackedEnvValues = BTreeMap<Str, Option<EnvValueHash>>;
type TrackedEnvQueryValues = BTreeMap<TrackedEnvQuery, BTreeMap<Str, EnvValueHash>>;

/// Decide whether a finished, exit-0 spawn may be cached, and store it if so.
///
/// Returns a single [`CacheUpdateOutcome`] for the caller's `finish()` call;
/// this function never reports by itself. The guard clauses run in priority
/// order — each names the reason the run is *not* cached, and only a run that
/// passes them all is stored. A run cancelled by Ctrl-C or fast-fail
/// (`stop_token`) isn't cached, unless storing it has already begun.
///
/// The caller waits for this before it starts the task's dependents, which
/// could change the files. The work on them runs off the scheduler's thread
/// (see [`create_entry`]).
#[cfg_attr(
    fspy,
    expect(
        clippy::too_many_arguments,
        reason = "the run's full context is genuinely needed to decide and store the cache entry"
    )
)]
pub(super) async fn update_cache(
    cache: &ExecutionCache,
    workspace_root: &Arc<AbsolutePath>,
    cache_dir: &AbsolutePath,
    state: CacheState<'_>,
    #[cfg(fspy)] path_accesses: Option<TrackedAccesses>,
    reports: Reports,
    duration: Duration,
    stop_token: &CancellationToken,
) -> CacheUpdateOutcome {
    let CacheState { metadata, globbed_inputs, std_outputs, tracking } = state;
    let fspy = tracking.fspy;

    if reports.cache_disabled {
        // A runner-aware tool short-circuited caching via `disableCache()`
        // (e.g. a dev server with no deterministic output).
        return CacheUpdateOutcome::NotUpdated(CacheNotUpdatedReason::ToolRequested);
    }

    let entry = {
        let (metadata, reader) = (Arc::clone(metadata), Arc::clone(cache.fingerprint_reader()));
        let (root, dir) = (Arc::clone(workspace_root), cache_dir.to_absolute_path_buf());
        cache.run_update(stop_token, move || {
            create_entry(
                &reader,
                &root,
                &dir,
                &metadata,
                fspy.as_ref(),
                globbed_inputs,
                std_outputs,
                #[cfg(fspy)]
                path_accesses.as_ref(),
                &reports,
                duration,
            )
        })
    };
    let new_cache_value = match entry.await {
        Some(Ok(value)) => value,
        Some(Err(outcome)) => return outcome,
        // Cancelled (Ctrl-C or sibling failure) — result is untrustworthy.
        None => return CacheUpdateOutcome::NotUpdated(CacheNotUpdatedReason::Cancelled),
    };
    match cache.update(metadata, new_cache_value, cache_dir).await {
        Ok(upload_error) => CacheUpdateOutcome::Updated { upload_error },
        Err(err) => CacheUpdateOutcome::Failed(ExecutionError::Cache {
            kind: CacheErrorKind::Update,
            source: err,
        }),
    }
}

/// The part of [`update_cache`] that works on the files of the task: create
/// its cache entry, and archive its outputs in `cache_dir`. It can read a lot,
/// so it doesn't run on the scheduler's thread, where it would hold up every
/// other task. Returns the update's outcome if the run can't be cached.
#[expect(
    clippy::too_many_arguments,
    reason = "the run's full context is genuinely needed to create the cache entry"
)]
fn create_entry(
    reader: &FingerprintReader,
    workspace_root: &AbsolutePath,
    cache_dir: &AbsolutePath,
    metadata: &CacheMetadata,
    fspy: Option<&super::FspyTracking>,
    globbed_inputs: BTreeMap<RelativePathBuf, u64>,
    std_outputs: Vec<StdOutput>,
    #[cfg(fspy)] path_accesses: Option<&TrackedAccesses>,
    reports: &Reports,
    duration: Duration,
) -> Result<CacheEntryValue, CacheUpdateOutcome> {
    // Tool-reported paths to exclude from auto input tracking. Absolute paths
    // are normalized to workspace-relative; anything outside is dropped.
    let ignored_input_rels: FxHashSet<RelativePathBuf> =
        normalize_ignored_paths(&reports.ignored_inputs, workspace_root);
    let ignored_output_rels: FxHashSet<RelativePathBuf> =
        normalize_ignored_paths(&reports.ignored_outputs, workspace_root);

    // The accesses, or `None` when the task was not tracked at all. An
    // `Err` means tracking could not record everything it did, so what
    // arrived is a subset of what it touched, and an entry
    // built from a subset would replay with inputs and outputs missing.
    #[cfg(fspy)]
    let path_accesses = match path_accesses {
        Some(TrackedAccesses::Recorded(accesses)) => Some(accesses),
        Some(TrackedAccesses::Incomplete(reason)) => {
            return Err(CacheUpdateOutcome::NotUpdated(CacheNotUpdatedReason::TrackingIncomplete(
                reason.clone(),
            )));
        }
        Some(TrackedAccesses::NestedTracking) => {
            return Err(CacheUpdateOutcome::NotUpdated(CacheNotUpdatedReason::NestedTracking));
        }
        None => None,
    };

    // Every schema version's folder is in the task cache, not only this one.
    let cache_root = relative_cache_root(cache_dir, workspace_root);

    let fspy_outcome = observe_fspy(
        #[cfg(fspy)]
        path_accesses,
        metadata,
        fspy,
        &ignored_input_rels,
        &ignored_output_rels,
        workspace_root,
        cache_root.as_deref(),
    );

    if fspy_outcome.is_none() && fspy.is_some() {
        // Task requested fspy auto-inference but this binary was built without
        // `cfg(fspy)`. Task ran, but we can't compute a valid cache entry
        // without tracked path accesses.
        return Err(CacheUpdateOutcome::NotUpdated(CacheNotUpdatedReason::FspyUnsupported));
    }

    // Collect tool-reported tracked envs for the post-run fingerprint. Env
    // names that the user already declared are skipped because their values
    // are already part of the spawn fingerprint.
    let (tracked_envs, tracked_env_queries) = match collect_tracked_reports(Some(reports), metadata)
    {
        Ok(tracked_reports) => tracked_reports,
        Err(err) => {
            return Err(CacheUpdateOutcome::Failed(ExecutionError::PostRunFingerprint(err)));
        }
    };

    let update_failed = |source| {
        CacheUpdateOutcome::Failed(ExecutionError::Cache { kind: CacheErrorKind::Update, source })
    };
    let outputs =
        Outputs::collect(metadata, fspy_outcome.as_ref(), workspace_root).map_err(update_failed)?;
    // Another task can change the outputs from here on. It includes the
    // fingerprint, since a task can read files that it writes.
    let versions = outputs.versions(workspace_root);

    // Paths already in globbed_inputs are skipped: they are hashed before
    // the run, so one that the task rewrote makes the next run miss instead
    // of hitting a stale entry.
    let (empty_path_reads, no_writes, no_globs) =
        (HashMap::default(), Rebuildable::default(), PathGlobSet::default());
    let path_reads = fspy_outcome.as_ref().map_or(&empty_path_reads, |o| &o.path_reads);
    let rebuildable = fspy_outcome.as_ref().map_or(&no_writes, |o| &o.rebuildable);
    // Listings leave out the entries input exclusions match, as reads do.
    let input_negative_globs = fspy.map_or(&no_globs, |fspy| &fspy.input_negative_globs);
    let post_run_fingerprint = match PostRunFingerprint::create(
        reader,
        path_reads,
        rebuildable,
        input_negative_globs,
        &ignored_input_rels,
        workspace_root,
        cache_root.as_deref(),
        &globbed_inputs,
        tracked_envs,
        tracked_env_queries,
    ) {
        Ok(fingerprint) => fingerprint,
        Err(err) => {
            return Err(CacheUpdateOutcome::Failed(ExecutionError::PostRunFingerprint(err)));
        }
    };

    let output_archive = outputs.archive(workspace_root, cache_dir).map_err(update_failed)?;
    if let Some(path) = outputs.changed_since(&versions, workspace_root) {
        if let Some(name) = output_archive {
            // Best-effort: nothing refers to it.
            let _ = std::fs::remove_file(cache_dir.join(name.as_str()).as_path());
        }
        return Err(CacheUpdateOutcome::NotUpdated(CacheNotUpdatedReason::OutputChanged(
            path.clone(),
        )));
    }

    Ok(CacheEntryValue {
        post_run_fingerprint,
        std_outputs: std_outputs.into(),
        duration,
        globbed_inputs,
        output_archive,
    })
}

/// Summarize the run's fspy observations. `Some` iff tracking was both
/// requested (`tracking.fspy.is_some()`) and compiled in (`cfg(fspy)`). On a
/// `cfg(not(fspy))` build this is always `None`, and [`update_cache`]
/// short-circuits to `FspyUnsupported` when tracking was needed.
///
/// `path_reads` is gated on `input_config.includes_auto`, filtered by
/// user-configured input negatives, and by tool-reported `ignoreInput` paths.
/// It includes the files and folders the task copied without opening them.
/// `rebuildable` takes every write and mkdir unfiltered, since what the task
/// can rebuild doesn't depend on what is archived. `path_writes` and
/// `empty_folders` are its written files and empty folders filtered by
/// user-configured output negatives and tool-reported `ignoreOutput` paths,
/// which decide what is archived; `path_writes` is gated on
/// `output_config.includes_auto`. Accesses in the task cache, the parent of
/// the schema version folder `cache_dir`, are left out of all of them.
#[cfg_attr(
    not(fspy),
    expect(clippy::missing_const_for_fn, reason = "the body is a no-op without fspy")
)]
fn observe_fspy(
    #[cfg(fspy)] path_accesses: Option<&fspy::PathAccessIterable>,
    metadata: &CacheMetadata,
    fspy: Option<&super::FspyTracking>,
    ignored_input_rels: &FxHashSet<RelativePathBuf>,
    ignored_output_rels: &FxHashSet<RelativePathBuf>,
    workspace_root: &AbsolutePath,
    cache_root: Option<&RelativePath>,
) -> Option<TrackingOutcome> {
    #[cfg(fspy)]
    {
        use super::tracked_accesses::TrackedPathAccesses;

        path_accesses.map(|raw| {
            let tracked = TrackedPathAccesses::from_raw(
                raw.iter(),
                workspace_root,
                cache_root,
                metadata.input_config.includes_auto,
            );
            let mut rebuildable = Rebuildable::new(tracked.path_writes, tracked.mkdirs);
            let filtered_path_reads: HashMap<RelativePathBuf, PathRead> =
                // fspy can be attached for auto-output-only tasks. In that
                // mode reads must not become inferred inputs.
                if metadata.input_config.includes_auto
                    && let Some(fspy) = fspy
                {
                    tracked
                        .path_reads
                        .iter()
                        .filter(|(path, _)| {
                            !fspy.input_negative_globs.is_match(path.as_str())
                                && !is_ignored(path, ignored_input_rels)
                        })
                        .map(|(path, read)| (path.clone(), *read))
                        .collect()
                } else {
                    HashMap::default()
                };
            let filter_outputs = |paths: &FxHashSet<RelativePathBuf>| {
                let Some(fspy) = fspy else {
                    return FxHashSet::default();
                };
                paths
                    .iter()
                    .filter(|path| {
                        !fspy.output_negative_globs.is_match(path.as_str())
                            && !is_ignored(path, ignored_output_rels)
                    })
                    .cloned()
                    .collect()
            };
            // Only fingerprints of the paths the task read ask about folders;
            // without them, the archive still takes the empty folders the
            // task made.
            rebuildable = if filtered_path_reads.is_empty() {
                rebuildable.with_empty_folders(workspace_root, cache_root)
            } else {
                rebuildable.with_folders(workspace_root, cache_root)
            };
            TrackingOutcome {
                path_reads: filtered_path_reads,
                // fspy can also be attached for auto-input-only tasks. In that
                // mode writes must not become auto outputs.
                path_writes: if metadata.output_config.includes_auto {
                    filter_outputs(rebuildable.written())
                } else {
                    FxHashSet::default()
                },
                empty_folders: filter_outputs(rebuildable.empty_folders()),
                rebuildable,
            }
        })
    }
    #[cfg(not(fspy))]
    {
        let _ =
            (metadata, fspy, ignored_input_rels, ignored_output_rels, workspace_root, cache_root);
        None
    }
}

fn collect_tracked_reports(
    reports: Option<&Reports>,
    metadata: &CacheMetadata,
) -> anyhow::Result<(TrackedEnvValues, TrackedEnvQueryValues)> {
    reports
        .map(|reports| {
            let tracked_envs = collect_tracked_envs(reports, metadata)?;
            let tracked_env_queries = collect_tracked_env_queries(reports)?;
            Ok::<_, anyhow::Error>((tracked_envs, tracked_env_queries))
        })
        .transpose()
        .map(Option::unwrap_or_default)
}

/// Normalize tool-reported absolute paths to cleaned workspace-relative paths.
/// Paths outside the workspace are dropped — they can't contribute to inputs
/// or outputs.
fn normalize_ignored_paths(
    paths: &FxHashSet<Arc<AbsolutePath>>,
    workspace_root: &AbsolutePath,
) -> FxHashSet<RelativePathBuf> {
    paths
        .iter()
        .filter_map(|p| p.strip_prefix(workspace_root).ok().flatten()?.clean().ok())
        .collect()
}

/// Whether `path` is covered by any `ignored` entry. An ignored entry matches
/// itself (exact file) and everything under it (directory subtree).
#[cfg(fspy)]
fn is_ignored(path: &RelativePathBuf, ignored: &FxHashSet<RelativePathBuf>) -> bool {
    if ignored.is_empty() {
        return false;
    }
    ignored.contains(path) || ignored.iter().any(|ig| path.strip_prefix(ig).is_some())
}

/// Select tool-reported env records to embed in the post-run fingerprint.
/// Names that the user already declared as fingerprinted are skipped because
/// their values are already in the spawn fingerprint.
fn collect_tracked_envs(
    reports: &Reports,
    metadata: &CacheMetadata,
) -> anyhow::Result<TrackedEnvValues> {
    let fingerprinted = &metadata.spawn_fingerprint.env_fingerprints().fingerprinted_envs;
    let mut tracked_envs = BTreeMap::new();

    for (name, value) in &reports.tracked_get_env {
        let name_str = name
            .inner()
            .to_str()
            .ok_or_else(|| anyhow::anyhow!("tracked env name is not valid UTF-8"))?;
        if fingerprinted.contains_key(name_str) {
            continue;
        }
        let value = value
            .as_ref()
            .map(|value| {
                let value_str = value.to_str().ok_or_else(|| {
                    anyhow::anyhow!("tracked env value for {name_str} is not valid UTF-8")
                })?;
                Ok::<_, anyhow::Error>(EnvValueHash::new(value_str))
            })
            .transpose()?;
        tracked_envs.insert(Str::from(name_str), value);
    }

    Ok(tracked_envs)
}

/// Select tool-reported bulk env query records to embed in the post-run
/// fingerprint. The full match-set is stored as value hashes.
fn collect_tracked_env_queries(reports: &Reports) -> anyhow::Result<TrackedEnvQueryValues> {
    let mut tracked_env_queries = BTreeMap::new();

    for (query, record) in &reports.tracked_get_envs {
        let mut matches = BTreeMap::new();
        for (name, value) in &record.matches {
            let name_str = name
                .inner()
                .to_str()
                .ok_or_else(|| anyhow::anyhow!("tracked env match name is not valid UTF-8"))?;
            let value_str = value.to_str().ok_or_else(|| {
                anyhow::anyhow!("tracked env match value for {name_str} is not valid UTF-8")
            })?;
            matches.insert(Str::from(name_str), EnvValueHash::new(value_str));
        }
        let query = match query {
            vt_server::EnvQuery::Glob(pattern) => {
                TrackedEnvQuery::Glob(Str::from(pattern.as_ref()))
            }
            vt_server::EnvQuery::Prefix(prefix) => {
                TrackedEnvQuery::Prefix(Str::from(prefix.as_ref()))
            }
        };
        tracked_env_queries.insert(query, matches);
    }

    Ok(tracked_env_queries)
}

/// What tells whether an output was written, replaced or removed.
#[derive(Debug, PartialEq, Eq)]
enum OutputVersion {
    Missing,
    /// Where a symlink leads, since the archive stores the link and not the file
    /// behind it.
    Link(OsString),
    File(FileVersion),
    /// The size and the modification time of a file, if its file system or a
    /// program that maps it keeps [`FileVersion`] from telling. Then a change
    /// that keeps both goes unnoticed.
    Times(u64, Option<SystemTime>),
    /// Only whether there is one matters, since the archive doesn't record what
    /// is in it.
    Folder,
}

impl OutputVersion {
    fn of_file(path: &AbsolutePath) -> Self {
        let Ok(metadata) = std::fs::symlink_metadata(path.as_path()) else {
            return Self::Missing;
        };
        if metadata.is_symlink() {
            return std::fs::read_link(path.as_path())
                .map_or(Self::Missing, |target| Self::Link(target.into_os_string()));
        }
        FileVersion::of_path(path)
            .map_or_else(|| Self::Times(metadata.len(), metadata.modified().ok()), Self::File)
    }

    fn is_rewritten_since(&self, earlier: &Self) -> bool {
        match (self, earlier) {
            (Self::File(version), Self::File(earlier)) => version.is_rewritten_since(earlier),
            _ => self != earlier,
        }
    }

    fn of_folder(path: &AbsolutePath) -> Self {
        let metadata = std::fs::symlink_metadata(path.as_path());
        if metadata.is_ok_and(|metadata| metadata.is_dir()) { Self::Folder } else { Self::Missing }
    }
}

/// The outputs of a task that just ran, sorted.
///
/// Output files are determined by:
/// - fspy-tracked writes (already empty when `output_config.includes_auto` is false)
/// - Positive output globs (always, if configured)
/// - Negative output globs and tool-reported `ignoreOutput` paths filter
///   fspy-tracked writes before [`Self::collect`] receives them
///
/// The empty folders the task made are archived as folders, filtered the
/// same way: all of them when `output_config.includes_auto`, otherwise those
/// a positive output glob matches, since the glob walk yields files only.
struct Outputs {
    files: Vec<RelativePathBuf>,
    folders: Vec<RelativePathBuf>,
}

impl Outputs {
    fn collect(
        cache_metadata: &CacheMetadata,
        tracking: Option<&TrackingOutcome>,
        workspace_root: &AbsolutePath,
    ) -> anyhow::Result<Self> {
        let output_config = &cache_metadata.output_config;

        let mut output_files: FxHashSet<RelativePathBuf> = FxHashSet::default();
        let mut output_folders: Vec<RelativePathBuf> = Vec::new();

        if let Some(t) = tracking {
            output_files.extend(t.path_writes.iter().cloned());
            if output_config.includes_auto {
                output_folders.extend(t.empty_folders.iter().cloned());
            } else if !output_config.positive_globs.is_empty() && !t.empty_folders.is_empty() {
                let positive_globs = PathGlobSet::new(&output_config.positive_globs)?;
                output_folders.extend(
                    t.empty_folders
                        .iter()
                        .filter(|dir| positive_globs.is_match(dir.as_str()))
                        .cloned(),
                );
            }
        }

        if !output_config.positive_globs.is_empty() {
            let glob_paths = glob::collect_glob_paths(
                workspace_root,
                &output_config.positive_globs,
                &output_config.negative_globs,
            )?;
            output_files.extend(glob_paths);
        }

        let mut files: Vec<RelativePathBuf> = output_files.into_iter().collect();
        files.sort();
        output_folders.sort();
        Ok(Self { files, folders: output_folders })
    }

    /// The version of each file, then of each folder.
    fn versions(&self, workspace_root: &AbsolutePath) -> Vec<OutputVersion> {
        let mut versions: Vec<_> = self
            .files
            .par_iter()
            .map(|path| OutputVersion::of_file(&workspace_root.join(path)))
            .collect();
        versions.extend(
            self.folders.iter().map(|path| OutputVersion::of_folder(&workspace_root.join(path))),
        );
        versions
    }

    /// The first output that was rewritten since `versions` were looked up. Tools
    /// often change only the metadata of a fresh output: pnpm makes the files of
    /// `bin` executable, for example, or links them. That mustn't keep the task
    /// from being cached.
    fn changed_since(
        &self,
        versions: &[OutputVersion],
        workspace_root: &AbsolutePath,
    ) -> Option<&RelativePathBuf> {
        let now = self.versions(workspace_root);
        let outputs = self.files.iter().chain(&self.folders);
        outputs
            .zip(versions.iter().zip(&now))
            .find(|(_, (before, now))| now.is_rewritten_since(before))
            .map(|(path, _)| path)
    }

    /// Create a tar.zst archive in the cache directory. Returns its file name,
    /// or `None` if there are no outputs.
    fn archive(
        &self,
        workspace_root: &AbsolutePath,
        cache_dir: &AbsolutePath,
    ) -> anyhow::Result<Option<Str>> {
        let Self { files, folders } = self;
        if files.is_empty() && folders.is_empty() {
            return Ok(None);
        }
        let archive_name: Str = vt_str::format!("{}.tar.zst", uuid::Uuid::new_v4());
        let archive_path = cache_dir.join(archive_name.as_str());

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
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;

    use rustc_hash::FxHashSet;
    use vt_path::{AbsolutePath, RelativePathBuf};

    use super::{OutputVersion, Outputs, normalize_ignored_paths};

    /// An empty output folder that is gone, or isn't a folder anymore, is
    /// noticed. Files in it are outputs of their own.
    #[test]
    fn output_folders_that_go_missing_are_noticed() {
        let tmp = tempfile::tempdir().unwrap();
        let root = AbsolutePath::new(tmp.path()).unwrap();
        let folder = RelativePathBuf::new("empty").unwrap();
        let full_path = root.join(&folder);
        std::fs::create_dir(&full_path).unwrap();
        let outputs = Outputs { files: Vec::new(), folders: vec![folder.clone()] };
        let versions = outputs.versions(root);
        std::fs::write(full_path.join("other"), "").unwrap();
        assert_eq!(outputs.changed_since(&versions, root), None);
        std::fs::remove_dir_all(&full_path).unwrap();
        assert_eq!(outputs.changed_since(&versions, root), Some(&folder));
        std::fs::write(&full_path, "").unwrap();
        assert_eq!(outputs.changed_since(&versions, root), Some(&folder));
    }

    /// A file whose [`super::FileVersion`] is unknown isn't taken for a missing
    /// one, and still shows most changes.
    #[test]
    fn times_tell_files_without_a_version_apart() {
        let times = |size, seconds| {
            OutputVersion::Times(
                size,
                Some(std::time::UNIX_EPOCH + std::time::Duration::from_secs(seconds)),
            )
        };
        assert_eq!(times(1, 1), times(1, 1));
        for other in [times(2, 1), times(1, 2), OutputVersion::Missing] {
            assert_ne!(times(1, 1), other);
        }
    }

    /// An output that another program truncates, replaces or removes while it's
    /// archived is noticed, even if its size ends up the same.
    #[test]
    fn outputs_that_change_while_archived_are_noticed() {
        let tmp = tempfile::TempDir::new().unwrap();
        let root = AbsolutePath::new(tmp.path()).unwrap();
        let path = |name: &str| RelativePathBuf::new(name).unwrap();
        let outputs =
            Outputs { files: vec![path("a"), path("b"), path("missing")], folders: Vec::new() };
        std::fs::write(root.join("a"), "one").unwrap();
        let rewrite = |name: &str| {
            std::fs::write(root.join("new"), "two").unwrap();
            std::fs::rename(root.join("new"), root.join(name)).unwrap();
        };
        rewrite("b");

        let versions = outputs.versions(root);
        assert_eq!(outputs.changed_since(&versions, root), None);
        // Reading doesn't count.
        assert_eq!(std::fs::read(root.join("b")).unwrap(), b"two");
        assert_eq!(outputs.changed_since(&versions, root), None);
        // Nor does another link to the file, as package managers make.
        std::fs::hard_link(root.join("a"), root.join("link")).unwrap();
        assert_eq!(outputs.changed_since(&versions, root), None);

        rewrite("b");
        assert_eq!(outputs.changed_since(&versions, root), Some(&path("b")));
        let versions = outputs.versions(root);
        std::fs::write(root.join("a"), "").unwrap();
        assert_eq!(outputs.changed_since(&versions, root), Some(&path("a")));
        let versions = outputs.versions(root);
        std::fs::remove_file(root.join("a")).unwrap();
        assert_eq!(outputs.changed_since(&versions, root), Some(&path("a")));
        let versions = outputs.versions(root);
        std::fs::write(root.join("missing"), "").unwrap();
        assert_eq!(outputs.changed_since(&versions, root), Some(&path("missing")));
    }

    /// The archive stores the link, so replacing it with the file behind it is a
    /// change, and writing to that file isn't.
    #[test]
    fn output_links_are_told_apart_from_their_targets() {
        let tmp = tempfile::tempdir().unwrap();
        let root = AbsolutePath::new(tmp.path()).unwrap();
        let link = RelativePathBuf::new("link").unwrap();
        let link_to = |target: &str| {
            let _ = std::fs::remove_file(root.join(&link));
            #[cfg(unix)]
            std::os::unix::fs::symlink(target, root.join(&link)).unwrap();
            #[cfg(windows)]
            std::os::windows::fs::symlink_file(target, root.join(&link)).unwrap();
        };
        std::fs::write(root.join("target"), "one").unwrap();
        std::fs::hard_link(root.join("target"), root.join("same")).unwrap();
        link_to("target");
        let outputs = Outputs { files: vec![link.clone()], folders: Vec::new() };

        let versions = outputs.versions(root);
        std::fs::write(root.join("target"), "longer").unwrap();
        assert_eq!(outputs.changed_since(&versions, root), None);
        link_to("same");
        assert_eq!(outputs.changed_since(&versions, root), Some(&link));

        let versions = outputs.versions(root);
        std::fs::remove_file(root.join(&link)).unwrap();
        std::fs::hard_link(root.join("target"), root.join(&link)).unwrap();
        assert_eq!(outputs.changed_since(&versions, root), Some(&link));
        let versions = outputs.versions(root);
        link_to("target");
        assert_eq!(outputs.changed_since(&versions, root), Some(&link));
    }

    #[test]
    fn normalize_ignored_paths_cleans_relative_components() {
        let workspace_root =
            AbsolutePath::new(if cfg!(windows) { r"C:\repo" } else { "/repo" }).unwrap();
        let ignored =
            workspace_root.join(if cfg!(windows) { r"pkg\..\cache" } else { "pkg/../cache" });
        let mut ignored_paths = FxHashSet::default();
        ignored_paths.insert(Arc::<AbsolutePath>::from(ignored));

        let normalized = normalize_ignored_paths(&ignored_paths, workspace_root);

        let expected = RelativePathBuf::new("cache").unwrap();
        assert!(normalized.contains(&expected));
    }
}
