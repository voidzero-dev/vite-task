//! Post-run cache update: record the files a finished spawn put into the
//! workspace, decide whether the spawn may be cached and, if so, store its
//! fingerprint, captured output, and output archive.

use std::{
    collections::BTreeMap,
    sync::Arc,
    time::{Duration, Instant},
};

use rustc_hash::FxHashSet;
use tokio_util::sync::CancellationToken;
use vt_glob::path::PathGlobSet;
use vt_graph::config::ResolvedGlobConfig;
use vt_path::{AbsolutePath, RelativePath, RelativePathBuf};
use vt_plan::cache_metadata::{CacheMetadata, EnvValueHash};
use vt_server::Reports;
use vt_str::Str;

#[cfg(fspy)]
use super::spawn::TrackedAccesses;
use super::{
    CacheState,
    fingerprint::{PathRead, PostRunFingerprint, TrackedEnvQuery},
    glob,
    ignored_paths::relative_cache_root,
    rebuildable::Rebuildable,
};
use crate::{
    collections::HashMap,
    session::{
        cache::{
            CacheEntryValue, ExecutionCache, archive,
            model::{self, Origin},
            owned::{self, OwnedOutputs, RunWrites, Stamps},
        },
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
    /// The `path_writes` that the task also read, listed or looked at,
    /// whatever its input config leaves out.
    read_writes: FxHashSet<RelativePathBuf>,
    /// What the task can rebuild, from every write, rename target and mkdir
    /// fspy recorded before output exclusions and `ignoreOutput` paths are
    /// applied, with the files under a renamed folder in place of the folder.
    rebuildable: Rebuildable,
}

type TrackedEnvValues = BTreeMap<Str, Option<EnvValueHash>>;
type TrackedEnvQueryValues = BTreeMap<TrackedEnvQuery, BTreeMap<Str, EnvValueHash>>;

/// The stamps of the files that the task's output globs match now, taken
/// before the task starts: a file that has the same stamp after the run is
/// one the task didn't write. `None` for a task without output globs, or if
/// the files can't be listed.
pub(super) fn stamp_globbed_outputs(
    metadata: &CacheMetadata,
    workspace_root: &AbsolutePath,
) -> Option<Stamps> {
    let output_config = &metadata.output_config;
    if output_config.positive_globs.is_empty() {
        return None;
    }
    let paths = glob::collect_glob_paths(
        workspace_root,
        &output_config.positive_globs,
        &output_config.negative_globs,
    )
    .inspect_err(|err| tracing::debug!(?err, "failed to list the outputs before the run"))
    .ok()?;
    Some(owned::stamps(workspace_root, &paths))
}

/// What a finished spawn left, read once: [`observe`] records the files the
/// task owns from it, and [`update_cache`] stores the run's result from it.
pub(super) struct Observed {
    /// Tool-reported paths to exclude from auto input tracking.
    ignored_input_rels: FxHashSet<RelativePathBuf>,
    /// Every schema version's folder is in the task cache, not only this one.
    cache_root: Option<RelativePathBuf>,
    /// `None` when the task wasn't tracked, when tracking couldn't record
    /// everything, and when the tools' reports didn't arrive.
    fspy_outcome: Option<TrackingOutcome>,
    /// The files the task's output globs match, if it has output globs.
    globbed_outputs: Option<anyhow::Result<Vec<RelativePathBuf>>>,
    /// The files the task owns now that the run is done, which the archive
    /// of the run's result takes. `None` if they couldn't be recorded.
    owned_outputs: Option<OwnedOutputs>,
}

/// Read what a finished spawn in cached mode left, and record the files it
/// put into the workspace as the task's (see [`owned`]). This doesn't depend
/// on the spawn's exit status or on whether its result is stored: the files a
/// failed run wrote are the task's too.
///
/// `reports` is `None` when the tools' reports didn't arrive. The paths they
/// asked to leave out are then unknown, so the tracked writes aren't used.
pub(super) fn observe(
    cache: &ExecutionCache,
    workspace_root: &AbsolutePath,
    cache_dir: &AbsolutePath,
    state: &CacheState<'_>,
    #[cfg(fspy)] path_accesses: Option<&TrackedAccesses>,
    reports: Option<&Reports>,
) -> Observed {
    let metadata = state.metadata;
    // Absolute paths are normalized to workspace-relative; anything outside
    // is dropped.
    let ignored_input_rels: FxHashSet<RelativePathBuf> = reports
        .map(|r| normalize_ignored_paths(&r.ignored_inputs, workspace_root))
        .unwrap_or_default();
    let ignored_output_rels: FxHashSet<RelativePathBuf> = reports
        .map(|r| normalize_ignored_paths(&r.ignored_outputs, workspace_root))
        .unwrap_or_default();
    let cache_root = relative_cache_root(cache_dir, workspace_root);

    // Accesses that tracking couldn't record in full are a subset of what
    // the task touched, and aren't used.
    #[cfg(fspy)]
    let path_accesses = match path_accesses {
        Some(TrackedAccesses::Recorded(accesses)) if reports.is_some() => Some(accesses),
        _ => None,
    };
    let fspy_outcome = observe_fspy(
        #[cfg(fspy)]
        path_accesses,
        metadata,
        state.tracking.fspy.as_ref(),
        &ignored_input_rels,
        &ignored_output_rels,
        workspace_root,
        cache_root.as_deref(),
    );

    let output_config = &metadata.output_config;
    let globbed_outputs = (!output_config.positive_globs.is_empty()).then(|| {
        glob::collect_glob_paths(
            workspace_root,
            &output_config.positive_globs,
            &output_config.negative_globs,
        )
    });

    let globbed = state
        .outputs_before
        .as_ref()
        .zip(globbed_outputs.as_ref().and_then(|outputs| outputs.as_ref().ok()));
    let owned_outputs = cache.record_owned_outputs(
        metadata,
        &RunWrites {
            globbed: globbed.map(|(before, outputs)| (before, &outputs[..])),
            tracked: fspy_outcome
                .as_ref()
                .map(|outcome| (&outcome.path_writes, &outcome.read_writes)),
        },
        workspace_root,
    );

    Observed { ignored_input_rels, cache_root, fspy_outcome, globbed_outputs, owned_outputs }
}

/// Decide whether a finished, exit-0 spawn may be cached, and store it if so.
///
/// Returns a single [`CacheUpdateOutcome`] for the caller's `finish()` call;
/// this function never reports by itself. The guard clauses run in priority
/// order — each names the reason the run is *not* cached, and only a run that
/// passes them all is stored. A run cancelled by Ctrl-C or fast-fail
/// (`stop_token`) isn't cached.
#[expect(
    clippy::too_many_arguments,
    reason = "the run's full context is genuinely needed to decide and store the cache entry"
)]
pub(super) async fn update_cache(
    cache: &ExecutionCache,
    workspace_root: &Arc<AbsolutePath>,
    cache_dir: &AbsolutePath,
    state: CacheState<'_>,
    #[cfg(fspy)] path_accesses: Option<&TrackedAccesses>,
    reports: Option<&Reports>,
    observed: Observed,
    duration: Duration,
    stop_token: &CancellationToken,
) -> CacheUpdateOutcome {
    let CacheState { metadata, globbed_inputs, std_outputs, tracking, outputs_before: _ } = state;
    let fspy = tracking.fspy.as_ref();

    if let Some(reports) = reports
        && reports.cache_disabled
    {
        // A runner-aware tool short-circuited caching via `disableCache()`
        // (e.g. a dev server with no deterministic output).
        return CacheUpdateOutcome::NotUpdated(CacheNotUpdatedReason::ToolRequested);
    }

    if stop_token.is_cancelled() {
        // Cancelled (Ctrl-C or sibling failure) — result is untrustworthy.
        return CacheUpdateOutcome::NotUpdated(CacheNotUpdatedReason::Cancelled);
    }

    // Tracking that could not record everything the task did leaves a subset
    // of what it touched, and an entry built from a subset would replay with
    // inputs and outputs missing.
    #[cfg(fspy)]
    match path_accesses {
        Some(TrackedAccesses::Incomplete(reason)) => {
            return CacheUpdateOutcome::NotUpdated(CacheNotUpdatedReason::TrackingIncomplete(
                reason.clone(),
            ));
        }
        Some(TrackedAccesses::NestedTracking) => {
            return CacheUpdateOutcome::NotUpdated(CacheNotUpdatedReason::NestedTracking);
        }
        Some(TrackedAccesses::Recorded(_)) | None => {}
    }

    let Observed { ignored_input_rels, cache_root, fspy_outcome, globbed_outputs, owned_outputs } =
        observed;

    if fspy_outcome.is_none() && fspy.is_some() {
        // Task requested fspy auto-inference but this binary was built without
        // `cfg(fspy)`. Task ran, but we can't compute a valid cache entry
        // without tracked path accesses.
        return CacheUpdateOutcome::NotUpdated(CacheNotUpdatedReason::FspyUnsupported);
    }

    // Collect tool-reported tracked envs for the post-run fingerprint. Env
    // names that the user already declared are skipped because their values
    // are already part of the spawn fingerprint.
    let (tracked_envs, tracked_env_queries) = match collect_tracked_reports(reports, metadata) {
        Ok(tracked_reports) => tracked_reports,
        Err(err) => return CacheUpdateOutcome::Failed(ExecutionError::PostRunFingerprint(err)),
    };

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
        Err(err) => return CacheUpdateOutcome::Failed(ExecutionError::PostRunFingerprint(err)),
    };

    let output_archive = match collect_and_archive_outputs(
        &metadata.output_config,
        fspy_outcome.as_ref(),
        globbed_outputs,
        owned_outputs.as_ref(),
        workspace_root,
        cache_dir,
    ) {
        Ok(archive) => archive,
        Err(err) => {
            return CacheUpdateOutcome::Failed(ExecutionError::Cache {
                kind: CacheErrorKind::Update,
                source: err,
            });
        }
    };

    let new_cache_value = CacheEntryValue {
        post_run_fingerprint,
        std_outputs: std_outputs.into(),
        duration,
        globbed_inputs,
        output_archive,
        // Set when the result is recorded.
        origin: Origin::unknown(),
    };
    match cache.update(metadata, new_cache_value, cache_dir).await {
        Ok(upload_error) => CacheUpdateOutcome::Updated { upload_error },
        Err(err) => CacheUpdateOutcome::Failed(ExecutionError::Cache {
            kind: CacheErrorKind::Update,
            source: err,
        }),
    }
}

/// Summarize the run's fspy observations. `Some` iff tracking was both
/// requested (`tracking.fspy.is_some()`) and compiled in (`cfg(fspy)`). On a
/// `cfg(not(fspy))` build this is always `None`, and [`update_cache`]
/// short-circuits to `FspyUnsupported` when tracking was needed.
///
/// `read_writes` is taken from every read, before the input filters below.
///
/// `path_reads` is gated on `input_config.includes_auto`, filtered by
/// user-configured input negatives, and by tool-reported `ignoreInput` paths.
/// `rebuildable` takes every write, rename target and mkdir unfiltered, since
/// what the task can rebuild doesn't depend on what is archived, and expands
/// renamed folders into the files under them. `path_writes` and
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
    fspy: Option<&super::FspyTracking<'_>>,
    ignored_input_rels: &FxHashSet<RelativePathBuf>,
    ignored_output_rels: &FxHashSet<RelativePathBuf>,
    workspace_root: &AbsolutePath,
    cache_root: Option<&RelativePath>,
) -> Option<TrackingOutcome> {
    #[cfg(fspy)]
    {
        use super::tracked_accesses::TrackedPathAccesses;

        path_accesses.map(|raw| {
            let tracked = TrackedPathAccesses::from_raw(raw, workspace_root, cache_root);
            let mut rebuildable = Rebuildable::new(
                tracked.path_writes,
                tracked.rename_targets,
                tracked.mkdirs,
                workspace_root,
                cache_root,
            );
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
            // fspy can also be attached for auto-input-only tasks. In that
            // mode writes must not become auto outputs.
            let path_writes = if metadata.output_config.includes_auto {
                filter_outputs(rebuildable.written())
            } else {
                FxHashSet::default()
            };
            let read_writes = path_writes
                .iter()
                .filter(|path| tracked.path_reads.contains_key(*path))
                .cloned()
                .collect();
            TrackingOutcome {
                path_reads: filtered_path_reads,
                path_writes,
                empty_folders: filter_outputs(rebuildable.empty_folders()),
                read_writes,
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

/// Collect output files and create a tar.zst archive in the cache directory.
///
/// Output files are determined by:
/// - fspy-tracked writes (already empty when `output_config.includes_auto` is false)
/// - Positive output globs (always, if configured): the files they match are
///   `globbed_outputs`, listed after the run
/// - `owned_outputs`, the files the task owns once the run is done (see
///   [`owned`]): next to the files this run wrote, the outputs of an earlier
///   run or hit that it left as they were. An incremental tool leaves the
///   outputs whose sources didn't change, and a hit of this result needs
///   them too. A file that is gone, that changed since the task wrote it, or
///   that the `output` config no longer takes is no longer owned, so it
///   isn't added. `None` if the owned files couldn't be recorded: the
///   archive then holds the files of the two lists above alone.
/// - Negative output globs and tool-reported `ignoreOutput` paths filter
///   fspy-tracked writes before this function receives them
///
/// The empty folders the task made are archived as folders, filtered the
/// same way: all of them when `output_config.includes_auto`, otherwise those
/// a positive output glob matches, since the glob walk yields files only.
///
/// Returns `Some(archive_filename)` if files or folders were archived, `None`
/// if there are no outputs.
fn collect_and_archive_outputs(
    output_config: &ResolvedGlobConfig,
    tracking: Option<&TrackingOutcome>,
    globbed_outputs: Option<anyhow::Result<Vec<RelativePathBuf>>>,
    owned_outputs: Option<&OwnedOutputs>,
    workspace_root: &AbsolutePath,
    cache_dir: &AbsolutePath,
) -> anyhow::Result<Option<Str>> {
    let mut output_files: FxHashSet<RelativePathBuf> = FxHashSet::default();
    let mut output_folders: Vec<RelativePathBuf> = Vec::new();

    if let Some(t) = tracking {
        output_files.extend(t.path_writes.iter().cloned());
        if output_config.includes_auto {
            output_folders.extend(t.empty_folders.iter().cloned());
        } else if !output_config.positive_globs.is_empty() && !t.empty_folders.is_empty() {
            let positive_globs = PathGlobSet::new(&output_config.positive_globs)?;
            output_folders.extend(
                t.empty_folders.iter().filter(|dir| positive_globs.is_match(dir.as_str())).cloned(),
            );
        }
    }

    if let Some(glob_paths) = globbed_outputs {
        output_files.extend(glob_paths?);
    }

    if let Some(owned_outputs) = owned_outputs {
        output_files.extend(owned_outputs.paths().cloned());
    }

    if output_files.is_empty() && output_folders.is_empty() {
        return Ok(None);
    }

    let mut sorted_files: Vec<RelativePathBuf> = output_files.into_iter().collect();
    sorted_files.sort();
    output_folders.sort();

    // The archive takes the name of its result's key once the result is
    // recorded. Until then it has a name no result refers to, which trimming
    // removes if the run stops before it's renamed.
    let archive_name: Str = vt_str::format!("{}/{}.tmp", model::ARCHIVES_DIR, uuid::Uuid::new_v4());
    let archive_path = cache_dir.join(archive_name.as_str());
    if let Some(folder) = archive_path.parent() {
        std::fs::create_dir_all(folder.as_path())?;
    }

    let start = Instant::now();
    archive::create_output_archive(workspace_root, &sorted_files, &output_folders, &archive_path)?;
    tracing::debug!(
        files = sorted_files.len(),
        folders = output_folders.len(),
        bytes = archive::file_size(&archive_path),
        elapsed = ?start.elapsed(),
        "archived the outputs"
    );

    Ok(Some(archive_name))
}

#[cfg(test)]
mod tests {
    use std::{fs, sync::Arc};

    use rustc_hash::FxHashSet;
    use tempfile::TempDir;
    use vt_graph::config::ResolvedGlobConfig;
    use vt_path::{AbsolutePath, AbsolutePathBuf, RelativePathBuf};
    use vt_str::Str;

    use super::{
        HashMap, OwnedOutputs, Rebuildable, RunWrites, TrackingOutcome, archive,
        collect_and_archive_outputs, normalize_ignored_paths,
    };
    use crate::session::cache::owned::OutputFilter;

    fn workspace() -> (TempDir, AbsolutePathBuf) {
        let tmp = TempDir::new().unwrap();
        let root = AbsolutePathBuf::new(tmp.path().to_path_buf()).unwrap();
        (tmp, root)
    }

    /// Write `content` to `path` under `root`, making its folders. A file's
    /// size is part of its stamp, so content of another length changes it.
    fn write(root: &AbsolutePath, path: &str, content: &str) {
        let path = root.join(path);
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(&path, content).unwrap();
    }

    fn output_config(auto: bool, negative: &[&str]) -> ResolvedGlobConfig {
        ResolvedGlobConfig {
            includes_auto: auto,
            positive_globs: [].into(),
            negative_globs: negative.iter().map(|glob| Str::from(*glob)).collect(),
        }
    }

    /// A finished run of a task with inferred outputs that wrote `written`,
    /// as [`super::observe`] and [`super::update_cache`] handle it. Returns
    /// what the task owns after it, and the files its archive holds: with
    /// the owned files, and as when they couldn't be recorded.
    fn tracked_run(
        root: &AbsolutePath,
        owned: &OwnedOutputs,
        config: &ResolvedGlobConfig,
        written: &[&str],
    ) -> (OwnedOutputs, Vec<Str>, Vec<Str>) {
        let path_writes: FxHashSet<RelativePathBuf> =
            written.iter().map(|path| RelativePathBuf::new(*path).unwrap()).collect();
        let read_writes = FxHashSet::default();
        let writes = RunWrites { globbed: None, tracked: Some((&path_writes, &read_writes)) };
        let owned = owned.after_run(&OutputFilter::new(config).unwrap(), &writes, root);
        let tracking = TrackingOutcome {
            path_reads: HashMap::default(),
            path_writes,
            empty_folders: FxHashSet::default(),
            read_writes,
            rebuildable: Rebuildable::default(),
        };
        let (_cache, cache_dir) = workspace();
        let archived = |owned: Option<&OwnedOutputs>| {
            collect_and_archive_outputs(config, Some(&tracking), None, owned, root, &cache_dir)
                .unwrap()
                .map(|name| archive::list_output_files(&cache_dir.join(name.as_str())).unwrap())
                .unwrap_or_default()
        };
        let (with_owned, without_owned) = (archived(Some(&owned)), archived(None));
        (owned, with_owned, without_owned)
    }

    /// An incremental tool rewrites only the outputs whose sources changed.
    /// The result of such a run depends on the outputs it left too.
    #[test]
    fn a_run_archives_the_owned_files_it_left_unchanged() {
        let (_tmp, root) = workspace();
        let config = output_config(true, &[]);
        write(&root, "dist/a.js", "a");
        write(&root, "dist/b.js", "b");
        let (owned, archived, _) =
            tracked_run(&root, &OwnedOutputs::default(), &config, &["dist/a.js", "dist/b.js"]);
        assert_eq!(archived, ["dist/a.js", "dist/b.js"]);

        // The next run rewrites `b.js` alone.
        write(&root, "dist/b.js", "b, again");
        let (owned, archived, without_owned) = tracked_run(&root, &owned, &config, &["dist/b.js"]);
        assert_eq!(archived, ["dist/a.js", "dist/b.js"]);
        // If the owned files can't be recorded, the archive holds what the
        // run wrote.
        assert_eq!(without_owned, ["dist/b.js"]);

        // A run that writes nothing archives every file it left.
        let (_, archived, without_owned) = tracked_run(&root, &owned, &config, &[]);
        assert_eq!(archived, ["dist/a.js", "dist/b.js"]);
        assert!(without_owned.is_empty());
    }

    /// A tool that cleans its output folder removes the files of the state
    /// before, and a file that something else changed is no longer the
    /// task's.
    #[test]
    fn a_run_does_not_archive_an_owned_file_that_is_gone_or_changed() {
        let (_tmp, root) = workspace();
        let config = output_config(true, &[]);
        for path in ["dist/gone.js", "dist/edited.js", "dist/kept.js"] {
            write(&root, path, "task");
        }
        let all = ["dist/gone.js", "dist/edited.js", "dist/kept.js"];
        let (owned, archived, _) = tracked_run(&root, &OwnedOutputs::default(), &config, &all);
        assert_eq!(archived, ["dist/edited.js", "dist/gone.js", "dist/kept.js"]);

        fs::remove_file(root.join("dist/gone.js")).unwrap();
        write(&root, "dist/edited.js", "by hand");
        write(&root, "dist/new.js", "task");
        let (_, archived, _) = tracked_run(&root, &owned, &config, &["dist/new.js"]);
        assert_eq!(archived, ["dist/kept.js", "dist/new.js"]);
    }

    #[test]
    fn a_run_does_not_archive_an_owned_file_the_output_config_no_longer_takes() {
        let (_tmp, root) = workspace();
        for path in ["dist/a.js", "dist/b.js", "dist/skip.js"] {
            write(&root, path, "task");
        }
        let all = ["dist/a.js", "dist/b.js", "dist/skip.js"];
        let (owned, archived, _) =
            tracked_run(&root, &OwnedOutputs::default(), &output_config(true, &[]), &all);
        assert_eq!(archived, all);

        // A negative glob now excludes `skip.js`, which is unchanged.
        let excluding = output_config(true, &["dist/skip.js"]);
        write(&root, "dist/b.js", "task, again");
        let (_, archived, _) = tracked_run(&root, &owned, &excluding, &["dist/b.js"]);
        assert_eq!(archived, ["dist/a.js", "dist/b.js"]);

        // With `output: []` the task has no outputs, so nothing is archived.
        let (_, archived, _) = tracked_run(&root, &owned, &output_config(false, &[]), &[]);
        assert!(archived.is_empty());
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
