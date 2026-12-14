//! Post-run cache update: record the files a finished spawn put into the
//! workspace under its configuration, decide whether the spawn may be cached
//! and, if so, store its fingerprint, captured output, and output archive.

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
            CacheEntryValue, ExecutionCache, RecordedRun, archive,
            model::{self, Origin},
            owned::{self, Accesses, FinishedRun, OutputFilter, OwnedOutputs, Stamps, Told},
            state::{Classified, StateFile, Tracked},
        },
        event::{
            BoundTo, CacheErrorKind, CacheNotUpdatedReason, CacheUpdateOutcome, ExecutionError,
        },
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
    /// Every path the task read, listed or looked at, whatever its input
    /// config leaves out.
    reads: HashMap<RelativePathBuf, PathRead>,
    /// `rebuildable`'s written files that the task also read, whatever its
    /// input and output config leave out, without the paths its tools
    /// reported as ignored outputs: the files that may carry state from run
    /// to run (see [`crate::session::cache::state`]). Empty when
    /// `output_config.includes_auto` is false.
    read_written: FxHashSet<RelativePathBuf>,
    /// The paths the task renamed a file or a folder to.
    rename_targets: FxHashSet<RelativePathBuf>,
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
/// run's configuration owns from it, and [`update_cache`] stores the run's
/// result from it.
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
    /// The envs the run's tools asked for, with what they got: part of what
    /// names the run's configuration, and of its result's fingerprint.
    tracked_reports: anyhow::Result<(TrackedEnvValues, TrackedEnvQueryValues)>,
    /// The files the run's configuration owns now that the run is done,
    /// which the archive of the run's result takes from, and what the run
    /// did to the files that the task's configurations had in the tree,
    /// which the result keeps. `None` if they couldn't be recorded.
    recorded: Option<RecordedRun>,
}

/// Read what a finished spawn in cached mode left, and record the files it
/// put into the workspace under the run's configuration (see [`owned`]).
/// This doesn't depend on whether the run's result is stored: the files of a
/// run that `failed` are recorded too, as a failed run's.
///
/// `reports` is `None` when the tools' reports didn't arrive. The paths they
/// asked to leave out are then unknown, so the tracked writes aren't used,
/// and the run counts as one whose tools asked for no env.
pub(super) fn observe(
    cache: &ExecutionCache,
    workspace_root: &AbsolutePath,
    cache_dir: &AbsolutePath,
    state: &CacheState<'_>,
    #[cfg(fspy)] path_accesses: Option<&TrackedAccesses>,
    reports: Option<&Reports>,
    failed: bool,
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

    // Tool-reported tracked envs. Env names that the user already declared
    // are skipped because their values are already part of the spawn
    // fingerprint. A result is stored under their digest, so the same digest
    // names the configuration that this run's files are recorded under.
    let tracked_reports = collect_tracked_reports(reports, metadata);
    let envs = match &tracked_reports {
        Ok((envs, queries)) => model::tracked_envs_digest(envs, queries)
            .inspect_err(|err| tracing::warn!(?err, "failed to digest the tracked envs"))
            .ok(),
        // The run's configuration is unknown, so its files aren't recorded.
        // `update_cache` reports the error if the run succeeded.
        Err(_) => None,
    };

    let globbed = state
        .outputs_before
        .as_ref()
        .zip(globbed_outputs.as_ref().and_then(|outputs| outputs.as_ref().ok()));
    // A path that the task read and didn't write may be state that an
    // earlier run recorded, which the task then read without changing it.
    let read_only = |path: &RelativePathBuf| {
        fspy_outcome.as_ref().is_some_and(|outcome| {
            outcome.reads.contains_key(path) && !outcome.rebuildable.written().contains(path)
        }) && !is_ignored(path, &ignored_output_rels)
    };
    let accesses = match &fspy_outcome {
        _ if !output_config.includes_auto => Accesses::NotInferred,
        None => Accesses::Unrecorded,
        Some(outcome) => Accesses::Recorded(Tracked {
            read_written: &outcome.read_written,
            read_only: &read_only,
            rename_targets: &outcome.rename_targets,
            reference: state.reference,
        }),
    };
    // A tool that empties a folder lists it first, or removes it whole.
    let listed: Option<FxHashSet<RelativePathBuf>> = fspy_outcome.as_ref().map(|outcome| {
        let listed = outcome.reads.iter().filter(|(_, read)| read.read_dir_entries);
        listed.map(|(path, _)| path.clone()).collect()
    });
    let recorded = envs.and_then(|envs| {
        cache.record_owned_outputs(
            metadata,
            &envs,
            &FinishedRun {
                globbed: globbed.map(|(before, outputs)| (before, &outputs[..])),
                tracked: fspy_outcome
                    .as_ref()
                    .map(|outcome| (&outcome.path_writes, &outcome.read_writes)),
                ignored_outputs: Some(&ignored_output_rels),
                failed,
                accesses,
                listed: listed.as_ref(),
                reference: state.reference,
            },
            &state.intact_outputs,
            workspace_root,
        )
    });

    Observed {
        ignored_input_rels,
        cache_root,
        fspy_outcome,
        globbed_outputs,
        tracked_reports,
        recorded,
    }
}

/// Why a finished, exit-0 spawn isn't cached whatever it wrote, if a reason
/// holds: the first of the guard clauses of [`update_cache`] that applies.
fn not_cached_reason(
    #[cfg(fspy)] path_accesses: Option<&TrackedAccesses>,
    reports: Option<&Reports>,
    stop_token: &CancellationToken,
) -> Option<CacheNotUpdatedReason> {
    if reports.is_some_and(|reports| reports.cache_disabled) {
        // A runner-aware tool short-circuited caching via `disableCache()`
        // (e.g. a dev server with no deterministic output).
        return Some(CacheNotUpdatedReason::ToolRequested);
    }

    if stop_token.is_cancelled() {
        // Cancelled (Ctrl-C or sibling failure): the result is untrustworthy.
        return Some(CacheNotUpdatedReason::Cancelled);
    }

    // Tracking that could not record everything the task did leaves a subset
    // of what it touched, and an entry built from a subset would replay with
    // inputs and outputs missing.
    #[cfg(fspy)]
    match path_accesses {
        Some(TrackedAccesses::Incomplete(reason)) => {
            return Some(CacheNotUpdatedReason::TrackingIncomplete(reason.clone()));
        }
        Some(TrackedAccesses::NestedTracking) => {
            return Some(CacheNotUpdatedReason::NestedTracking);
        }
        Some(TrackedAccesses::Recorded(_)) | None => {}
    }
    None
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
    let CacheState {
        metadata,
        globbed_inputs,
        std_outputs,
        tracking,
        outputs_before: _,
        intact_outputs: _,
        reference: _,
    } = state;
    let fspy = tracking.fspy.as_ref();

    if let Some(reason) = not_cached_reason(
        #[cfg(fspy)]
        path_accesses,
        reports,
        stop_token,
    ) {
        return CacheUpdateOutcome::NotUpdated(reason);
    }

    let Observed {
        ignored_input_rels,
        cache_root,
        fspy_outcome,
        globbed_outputs,
        tracked_reports,
        recorded,
    } = observed;
    // Without a record, the result tells nothing about the files that the
    // task's configurations had in the tree, and a lookup refuses it next
    // to one its archive lacks.
    let (owned_outputs, told, classified) = match recorded {
        Some(RecordedRun { owned, told, classified }) => (Some(owned), told, classified),
        None => (None, Told::default(), None),
    };
    // Whether the result is bound to this tree, and to which files (see
    // `crate::session::cache::state`). Without a classification, nothing
    // tells whether the archive of a task with inferred outputs holds every
    // file its outputs go with.
    let bound_to = match &classified {
        Some(classified) if classified.whole => None,
        Some(classified) => Some(BoundTo::files(&classified.unvouched)),
        None => metadata.output_config.includes_auto.then(BoundTo::default),
    };

    if fspy_outcome.is_none() && fspy.is_some() {
        // Task requested fspy auto-inference but this binary was built without
        // `cfg(fspy)`. Task ran, but we can't compute a valid cache entry
        // without tracked path accesses.
        return CacheUpdateOutcome::NotUpdated(CacheNotUpdatedReason::FspyUnsupported);
    }

    // The tool-reported tracked envs go into the post-run fingerprint.
    let (tracked_envs, tracked_env_queries) = match tracked_reports {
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

    let ArchivedOutputs { archive: output_archive, left_in_place, state, files } =
        match collect_and_archive_outputs(
            &metadata.output_config,
            fspy_outcome.as_ref(),
            globbed_outputs,
            owned_outputs.as_ref(),
            classified.as_ref(),
            workspace_root,
            cache_dir,
        ) {
            Ok(archived) => archived,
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
        left_in_place,
        told: told.without_archived(|path| files.binary_search(path).is_ok()),
        state,
        bound: bound_to.is_some(),
        // Set when the result is recorded.
        origin: Origin::unknown(),
    };
    match cache.update(metadata, new_cache_value, cache_dir).await {
        Ok(upload_error) => CacheUpdateOutcome::Updated { upload_error, bound_to },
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
/// `read_writes`, `reads` and `read_written` are taken from every read,
/// before the input filters below, and `read_written` from every written
/// file too, before the output filters.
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
            let rename_targets = tracked.rename_targets.clone();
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
            let read_written = if metadata.output_config.includes_auto {
                let written = rebuildable.written().iter();
                written
                    .filter(|path| {
                        tracked.path_reads.contains_key(*path)
                            && !is_ignored(path, ignored_output_rels)
                    })
                    .cloned()
                    .collect()
            } else {
                FxHashSet::default()
            };
            TrackingOutcome {
                path_reads: filtered_path_reads,
                path_writes,
                empty_folders: filter_outputs(rebuildable.empty_folders()),
                read_writes,
                reads: tracked.path_reads,
                read_written,
                rename_targets,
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

/// What [`collect_and_archive_outputs`] made of a run's outputs.
#[derive(Debug, Default)]
struct ArchivedOutputs {
    /// The archive's file name in the cache directory. `None` if the run has
    /// no outputs to archive.
    archive: Option<Str>,
    /// The files the run left in place, each with its content hash (see
    /// [`CacheEntryValue::left_in_place`]).
    left_in_place: BTreeMap<RelativePathBuf, u64>,
    /// The files that carried state into the run (see
    /// [`CacheEntryValue::state`]).
    state: BTreeMap<RelativePathBuf, StateFile>,
    /// The files that the archive holds, sorted.
    files: Vec<RelativePathBuf>,
}

/// Collect output files and create a tar.zst archive in the cache directory.
///
/// Output files are determined by:
/// - fspy-tracked writes (already empty when `output_config.includes_auto` is false)
/// - Positive output globs (always, if configured): the files they match are
///   `globbed_outputs`, listed after the run
/// - `owned_outputs`, the files the run's configuration owns once the run
///   is done (see [`owned`]): next to the files this run wrote, the outputs
///   of an earlier run or hit of the same configuration that it left as they
///   were. An incremental tool leaves the outputs whose sources didn't
///   change, and a hit of this result needs them too. For a run that
///   `classified` describes, the archive takes the ones that the run used
///   (see [`OwnedOutputs::carried`]): a file that the run neither wrote nor
///   read may belong to another state of the task, such as the output
///   folder that another value of an input file picks. The configuration
///   doesn't own a file that is gone, that changed since it wrote the file,
///   that the `output` config doesn't take, or that a tool reported as an
///   ignored output. Nor does it own the files of the task's other
///   configurations, such as another target's. `None` if the owned files
///   couldn't be recorded: the archive then holds the files of the two lists
///   above alone.
/// - Negative output globs and tool-reported `ignoreOutput` paths filter
///   fspy-tracked writes before this function receives them
///
/// An owned file that a failed run wrote and this run left as it was stays
/// out of the archive, unless one of the first two lists names it: it may be
/// junk of the failed run. It may also be an output that an incremental
/// compiler skips from then on, so the result names it with its content hash
/// instead, and is used only where the file is there. A file that can't be
/// hashed is left out.
///
/// The empty folders the task made are archived as folders, filtered the
/// same way: all of them when `output_config.includes_auto`, otherwise those
/// a positive output glob matches, since the glob walk yields files only.
///
/// `classified` tells which files carried state into the run, for a task
/// with inferred outputs (see [`crate::session::cache::state`]). The result
/// names each with its content hash and whether the archive holds it. The
/// archive of a whole result also takes the state that the run read without
/// writing it, where the `output` config takes the file: a hit in another
/// tree needs the state that the outputs go with.
fn collect_and_archive_outputs(
    output_config: &ResolvedGlobConfig,
    tracking: Option<&TrackingOutcome>,
    globbed_outputs: Option<anyhow::Result<Vec<RelativePathBuf>>>,
    owned_outputs: Option<&OwnedOutputs>,
    classified: Option<&Classified>,
    workspace_root: &AbsolutePath,
    cache_dir: &AbsolutePath,
) -> anyhow::Result<ArchivedOutputs> {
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

    let mut left_in_place = BTreeMap::new();
    if let Some(owned_outputs) = owned_outputs {
        let read = |path: &RelativePathBuf| tracking.is_some_and(|t| t.reads.contains_key(path));
        output_files.extend(owned_outputs.carried(classified, read).cloned());
        for path in owned_outputs.left_in_place().filter(|path| !output_files.contains(*path)) {
            match glob::hash_file_content(&workspace_root.join(path.as_str())) {
                Ok(hash) => {
                    left_in_place.insert(path.clone(), hash);
                }
                Err(err) => tracing::debug!(?err, %path, "failed to hash a file left in place"),
            }
        }
    }

    let mut state = BTreeMap::new();
    if let Some(classified) = classified {
        if classified.whole && !classified.read_only.is_empty() {
            let filter = OutputFilter::new(output_config)?;
            let taken = classified.read_only.iter().filter(|path| filter.takes(path));
            output_files.extend(taken.cloned());
        }
        for path in &classified.state {
            let hash = glob::hash_file_content(&workspace_root.join(path.as_str()))
                .inspect_err(|err| tracing::debug!(?err, %path, "failed to hash a state file"))
                .ok();
            state.insert(path.clone(), StateFile { hash, archived: output_files.contains(path) });
        }
    }

    if output_files.is_empty() && output_folders.is_empty() {
        return Ok(ArchivedOutputs { archive: None, left_in_place, state, files: Vec::new() });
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

    Ok(ArchivedOutputs { archive: Some(archive_name), left_in_place, state, files: sorted_files })
}

#[cfg(test)]
mod tests {
    use std::{collections::BTreeSet, fs, sync::Arc};

    use rustc_hash::FxHashSet;
    use tempfile::TempDir;
    use vt_graph::config::ResolvedGlobConfig;
    use vt_path::{AbsolutePath, AbsolutePathBuf, RelativePathBuf};
    use vt_str::Str;

    use super::{
        ArchivedOutputs, BTreeMap, Classified, FinishedRun, HashMap, OwnedOutputs, PathRead,
        Rebuildable, TrackingOutcome, archive, collect_and_archive_outputs,
        glob::hash_file_content, normalize_ignored_paths,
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

    fn paths(paths: &[&str]) -> FxHashSet<RelativePathBuf> {
        paths.iter().map(|path| RelativePathBuf::new(*path).unwrap()).collect()
    }

    /// What a configuration that owned `owned` owns after a run of a task
    /// with inferred outputs that wrote `written`, as [`super::observe`]
    /// records it.
    fn owned_after(
        root: &AbsolutePath,
        owned: &OwnedOutputs,
        config: &ResolvedGlobConfig,
        written: &[&str],
        failed: bool,
    ) -> OwnedOutputs {
        let (path_writes, read_writes) = (paths(written), FxHashSet::default());
        let run = FinishedRun {
            tracked: Some((&path_writes, &read_writes)),
            failed,
            ..FinishedRun::default()
        };
        owned.after_run(&OutputFilter::new(config).unwrap(), &run, root)
    }

    /// [`archived_reading`], for a run that looked at every file its
    /// configuration owns, as an incremental tool does that compares each
    /// output with its source.
    fn archived(
        root: &AbsolutePath,
        config: &ResolvedGlobConfig,
        written: &[&str],
        owned: Option<&OwnedOutputs>,
    ) -> (Vec<Str>, BTreeMap<RelativePathBuf, u64>) {
        let read: Vec<&str> =
            owned.iter().flat_map(|owned| owned.paths()).map(|path| path.as_str()).collect();
        archived_reading(root, config, written, &read, owned)
    }

    /// What [`super::update_cache`] archives of a successful run of a task
    /// with inferred outputs that wrote `written`, read `reads`, and carried
    /// no state in, given the files its configuration owns after it, if
    /// they could be recorded: the files the archive holds, and the ones
    /// the result names as left in place.
    fn archived_reading(
        root: &AbsolutePath,
        config: &ResolvedGlobConfig,
        written: &[&str],
        reads: &[&str],
        owned: Option<&OwnedOutputs>,
    ) -> (Vec<Str>, BTreeMap<RelativePathBuf, u64>) {
        let read = PathRead { read_dir_entries: false };
        let tracking = TrackingOutcome {
            path_reads: HashMap::default(),
            path_writes: paths(written),
            empty_folders: FxHashSet::default(),
            read_writes: FxHashSet::default(),
            reads: paths(reads).into_iter().map(|path| (path, read)).collect(),
            read_written: FxHashSet::default(),
            rename_targets: FxHashSet::default(),
            rebuildable: Rebuildable::default(),
        };
        // Tracking describes the run only where its files were recorded.
        let classified = owned.map(|_| Classified {
            made: BTreeSet::new(),
            state: BTreeSet::new(),
            read_only: BTreeSet::new(),
            unvouched: BTreeSet::new(),
            whole: true,
        });
        let (_cache, cache_dir) = workspace();
        let ArchivedOutputs { archive, left_in_place, .. } = collect_and_archive_outputs(
            config,
            Some(&tracking),
            None,
            owned,
            classified.as_ref(),
            root,
            &cache_dir,
        )
        .unwrap();
        let files = archive
            .map(|name| archive::list_output_files(&cache_dir.join(name.as_str())).unwrap())
            .unwrap_or_default();
        (files, left_in_place)
    }

    /// A successful run of a task with inferred outputs that wrote
    /// `written` and looked at every file it left, as [`super::observe`]
    /// and [`super::update_cache`] handle it. Returns what its
    /// configuration owns after it, and the files its archive holds: with
    /// the owned files, and as when they couldn't be recorded.
    fn tracked_run(
        root: &AbsolutePath,
        owned: &OwnedOutputs,
        config: &ResolvedGlobConfig,
        written: &[&str],
    ) -> (OwnedOutputs, Vec<Str>, Vec<Str>) {
        let owned = owned_after(root, owned, config, written, false);
        let (with_owned, _) = archived(root, config, written, Some(&owned));
        let (without_owned, _) = archived(root, config, written, None);
        (owned, with_owned, without_owned)
    }

    /// An incremental tool rewrites only the outputs whose sources changed,
    /// and looks at the others to tell. The result of such a run depends on
    /// the outputs it left too.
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

    /// A result holds the outputs of its own configuration. The files that
    /// another configuration of the task put next to them, such as another
    /// target's, stay out of its archive, though the run left them as they
    /// were.
    #[test]
    fn a_run_archives_the_files_of_its_own_configuration_alone() {
        let (_tmp, root) = workspace();
        let config = output_config(true, &[]);
        write(&root, "dist/client/index.js", "client");
        let (client, archived, _) =
            tracked_run(&root, &OwnedOutputs::default(), &config, &["dist/client/index.js"]);
        assert_eq!(archived, ["dist/client/index.js"]);

        // The server's first run starts from what the server owns: nothing.
        write(&root, "dist/server/index.js", "server");
        let (server, archived, _) =
            tracked_run(&root, &OwnedOutputs::default(), &config, &["dist/server/index.js"]);
        assert_eq!(archived, ["dist/server/index.js"]);

        // A run of each that writes nothing archives its own file.
        let (_, archived, _) = tracked_run(&root, &client, &config, &[]);
        assert_eq!(archived, ["dist/client/index.js"]);
        let (_, archived, _) = tracked_run(&root, &server, &config, &[]);
        assert_eq!(archived, ["dist/server/index.js"]);
    }

    /// An input file picks the folder that a build writes into, so one
    /// configuration owns the outputs of both folders. A run that builds
    /// into one folder never looks at the other. Its archive leaves that
    /// folder's files out: a hit of its result must not put them back. It
    /// holds a file that the run read, such as one it compared with what it
    /// would write.
    #[test]
    fn a_run_archives_no_owned_file_that_it_neither_wrote_nor_read() {
        let (_tmp, root) = workspace();
        let config = output_config(true, &[]);
        write(&root, "server/index.js", "server");
        write(&root, "client/compared.js", "compared");
        let first = ["server/index.js", "client/compared.js"];
        let owned = owned_after(&root, &OwnedOutputs::default(), &config, &first, false);

        write(&root, "client/index.js", "client");
        let written = ["client/index.js"];
        let owned = owned_after(&root, &owned, &config, &written, false);
        let all = ["client/compared.js", "client/index.js", "server/index.js"];
        assert_eq!(owned.paths().map(|path| path.as_str()).collect::<Vec<_>>(), all);

        let read = ["client/compared.js"];
        let (files, _) = archived_reading(&root, &config, &written, &read, Some(&owned));
        assert_eq!(files, ["client/compared.js", "client/index.js"]);
        let (files, _) = archived_reading(&root, &config, &written, &[], Some(&owned));
        assert_eq!(files, written);
    }

    /// What [`super::update_cache`] archives of a run that wrote `written`
    /// and that `classified` describes: the files the archive holds, and the
    /// state files the result names, each with whether the archive holds it.
    fn archived_state(
        root: &AbsolutePath,
        config: &ResolvedGlobConfig,
        written: &[&str],
        classified: &Classified,
    ) -> (Vec<Str>, Vec<(Str, bool)>) {
        let tracking = TrackingOutcome {
            path_reads: HashMap::default(),
            path_writes: paths(written),
            empty_folders: FxHashSet::default(),
            read_writes: FxHashSet::default(),
            reads: HashMap::default(),
            read_written: FxHashSet::default(),
            rename_targets: FxHashSet::default(),
            rebuildable: Rebuildable::default(),
        };
        let (_cache, cache_dir) = workspace();
        let ArchivedOutputs { archive, state, .. } = collect_and_archive_outputs(
            config,
            Some(&tracking),
            None,
            None,
            Some(classified),
            root,
            &cache_dir,
        )
        .unwrap();
        let files = archive
            .map(|name| archive::list_output_files(&cache_dir.join(name.as_str())).unwrap())
            .unwrap_or_default();
        let state = state
            .into_iter()
            .map(|(path, file)| {
                let hash = hash_file_content(&root.join(path.as_str())).ok();
                assert_eq!(file.hash, hash, "{path}");
                (Str::from(path.as_str()), file.archived)
            })
            .collect();
        (files, state)
    }

    /// A result names the files that carried state into its run, each with
    /// the hash of its content. The archive holds the ones the run wrote. It
    /// also takes the ones the run only read, if the result is whole and the
    /// `output` config takes the file: a hit in another tree needs the state
    /// its outputs go with.
    #[test]
    fn a_result_names_the_state_files_of_its_run() {
        let (_tmp, root) = workspace();
        write(&root, "dist/b.js", "b");
        write(&root, "tool.info", "info");
        write(&root, "other.info", "other");
        let rel = |path: &&str| RelativePathBuf::new(*path).unwrap();
        let classified = |state: &[&str], read_only: &[&str], whole| Classified {
            made: BTreeSet::new(),
            state: state.iter().map(rel).collect(),
            read_only: read_only.iter().map(rel).collect(),
            unvouched: BTreeSet::new(),
            whole,
        };
        let config = output_config(true, &[]);
        let info = |archived| (Str::from("tool.info"), archived);

        // The run wrote the state file: the archive holds it either way.
        let written = ["dist/b.js", "tool.info"];
        for whole in [true, false] {
            let (files, state) =
                archived_state(&root, &config, &written, &classified(&["tool.info"], &[], whole));
            assert_eq!(files, written);
            assert_eq!(state, [info(true)]);
        }

        // The run only read it: the archive of a whole result takes it, and
        // a result that is bound to its tree leaves it there.
        let read = classified(&["tool.info"], &["tool.info"], true);
        let (files, state) = archived_state(&root, &config, &["dist/b.js"], &read);
        assert_eq!(files, written);
        assert_eq!(state, [info(true)]);
        let bound = Classified { whole: false, ..read.clone() };
        let (files, state) = archived_state(&root, &config, &["dist/b.js"], &bound);
        assert_eq!(files, ["dist/b.js"]);
        assert_eq!(state, [info(false)]);

        // An output glob that leaves the file out keeps it out of the
        // archive, and the result still names it.
        let config = output_config(true, &["*.info"]);
        let (files, state) = archived_state(&root, &config, &["dist/b.js"], &read);
        assert_eq!(files, ["dist/b.js"]);
        assert_eq!(state, [info(false)]);

        // A state file that is gone by now has no hash, so nothing matches
        // it.
        let config = output_config(true, &[]);
        let gone = classified(&["gone.info", "other.info"], &[], false);
        let (files, state) = archived_state(&root, &config, &["dist/b.js"], &gone);
        assert_eq!(files, ["dist/b.js"]);
        assert_eq!(state, [(Str::from("gone.info"), false), (Str::from("other.info"), false)]);
    }

    /// A failed run stores no result. The successful run after it leaves a
    /// file the failed run wrote: its archive doesn't hold that file, and
    /// its result names the file with the hash of its content. So does the
    /// result of every successful run that leaves the file.
    #[test]
    fn a_result_names_what_a_failed_run_wrote_and_its_run_left() {
        let (_tmp, root) = workspace();
        let config = output_config(true, &[]);
        write(&root, "dist/a.js", "emitted");
        write(&root, "dist/half.js", "half");
        let failed = owned_after(
            &root,
            &OwnedOutputs::default(),
            &config,
            &["dist/a.js", "dist/half.js"],
            true,
        );
        let a = RelativePathBuf::new("dist/a.js").unwrap();
        let hash = hash_file_content(&root.join("dist/a.js")).unwrap();

        // The successful run writes `half.js` again, and `app.js`.
        write(&root, "dist/half.js", "whole");
        write(&root, "dist/app.js", "ok");
        let written = ["dist/app.js", "dist/half.js"];
        let owned = owned_after(&root, &failed, &config, &written, false);
        let (files, left_in_place) = archived(&root, &config, &written, Some(&owned));
        assert_eq!(files, written);
        assert_eq!(left_in_place, BTreeMap::from([(a.clone(), hash)]));

        // The next run leaves every file: the same archive, the same file
        // left in place.
        let owned = owned_after(&root, &owned, &config, &[], false);
        let (files, left_in_place) = archived(&root, &config, &[], Some(&owned));
        assert_eq!(files, written);
        assert_eq!(left_in_place, BTreeMap::from([(a, hash)]));

        // A run that writes `a.js` again archives it, and names nothing.
        write(&root, "dist/a.js", "emitted again");
        let owned = owned_after(&root, &owned, &config, &["dist/a.js"], false);
        let (files, left_in_place) = archived(&root, &config, &["dist/a.js"], Some(&owned));
        assert_eq!(files, ["dist/a.js", "dist/app.js", "dist/half.js"]);
        assert!(left_in_place.is_empty());
    }

    /// A file that a failed run wrote and that the output globs match is
    /// archived as every match is, so the result doesn't name it. One that
    /// can't be hashed is left out.
    #[test]
    fn a_result_names_no_file_its_archive_holds_or_that_cannot_be_hashed() {
        let (_tmp, root) = workspace();
        let config = output_config(true, &[]);
        write(&root, "dist/matched.js", "matched");
        write(&root, "dist/gone.js", "gone");
        let failed = owned_after(
            &root,
            &OwnedOutputs::default(),
            &config,
            &["dist/matched.js", "dist/gone.js"],
            true,
        );
        // The file goes after the record was made.
        fs::remove_file(root.join("dist/gone.js")).unwrap();
        let tracking = TrackingOutcome {
            path_reads: HashMap::default(),
            path_writes: FxHashSet::default(),
            empty_folders: FxHashSet::default(),
            read_writes: FxHashSet::default(),
            reads: HashMap::default(),
            read_written: FxHashSet::default(),
            rename_targets: FxHashSet::default(),
            rebuildable: Rebuildable::default(),
        };
        let (_cache, cache_dir) = workspace();
        let globbed = Some(Ok(vec![RelativePathBuf::new("dist/matched.js").unwrap()]));
        let ArchivedOutputs { archive, left_in_place, .. } = collect_and_archive_outputs(
            &config,
            Some(&tracking),
            globbed,
            Some(&failed),
            None,
            &root,
            &cache_dir,
        )
        .unwrap();
        let files = archive::list_output_files(&cache_dir.join(archive.unwrap().as_str())).unwrap();
        assert_eq!(files, ["dist/matched.js"]);
        assert!(left_in_place.is_empty());
    }

    /// A tool that cleans its output folder removes the files of the state
    /// before, and a file that something else changed is no longer the
    /// configuration's.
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
