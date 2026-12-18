//! Post-run cache update: decide whether a finished spawn may be cached and,
//! if so, store its fingerprint, captured output, and output archive.

use std::{
    collections::BTreeMap,
    sync::Arc,
    time::{Duration, Instant},
};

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
    fingerprint::{PathRead, PostRunFingerprint, TrackedEnvQuery},
    glob,
    ignored_paths::relative_cache_root,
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
    /// What the task can rebuild, from every write, rename target and mkdir
    /// fspy recorded before output exclusions and `ignoreOutput` paths are
    /// applied, with the files under a renamed folder in place of the folder.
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
/// (`stop_token`) isn't cached.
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
    #[cfg(fspy)] path_accesses: Option<&TrackedAccesses>,
    reports: Option<&Reports>,
    duration: Duration,
    stop_token: &CancellationToken,
) -> CacheUpdateOutcome {
    let CacheState { metadata, globbed_inputs, std_outputs, tracking } = state;
    let fspy = tracking.fspy.as_ref();

    if let Some(reports) = reports
        && reports.cache_disabled
    {
        // A runner-aware tool short-circuited caching via `disableCache()`
        // (e.g. a dev server with no deterministic output).
        return CacheUpdateOutcome::NotUpdated(CacheNotUpdatedReason::ToolRequested);
    }

    // Tool-reported paths to exclude from auto input tracking. Absolute paths
    // are normalized to workspace-relative; anything outside is dropped.
    let ignored_input_rels: FxHashSet<RelativePathBuf> =
        reports.map_or_default(|r| normalize_ignored_paths(&r.ignored_inputs, workspace_root));
    let ignored_output_rels: FxHashSet<RelativePathBuf> =
        reports.map_or_default(|r| normalize_ignored_paths(&r.ignored_outputs, workspace_root));

    if stop_token.is_cancelled() {
        // Cancelled (Ctrl-C or sibling failure) — result is untrustworthy.
        return CacheUpdateOutcome::NotUpdated(CacheNotUpdatedReason::Cancelled);
    }

    // The accesses, or `None` when the task was not tracked at all. An
    // `Err` means tracking could not record everything it did, so what
    // arrived is a subset of what it touched, and an entry
    // built from a subset would replay with inputs and outputs missing.
    #[cfg(fspy)]
    let path_accesses = match path_accesses {
        Some(TrackedAccesses::Recorded(accesses)) => Some(accesses),
        Some(TrackedAccesses::Incomplete(reason)) => {
            return CacheUpdateOutcome::NotUpdated(CacheNotUpdatedReason::TrackingIncomplete(
                reason.clone(),
            ));
        }
        Some(TrackedAccesses::NestedTracking) => {
            return CacheUpdateOutcome::NotUpdated(CacheNotUpdatedReason::NestedTracking);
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
        metadata,
        fspy_outcome.as_ref(),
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
                            !matches_on_disk(&fspy.input_negative_globs, path, workspace_root)
                                && !is_ignored(path, ignored_input_rels)
                        })
                        .map(|(path, read)| (path.clone(), *read))
                        .collect()
                } else {
                    HashMap::default()
                };
            // Unlike reads, outputs come in sets of a known kind, so each path
            // is matched as a file or as a folder without looking it up.
            let filter_outputs = |paths: &FxHashSet<RelativePathBuf>, are_folders: bool| {
                let Some(fspy) = fspy else {
                    return FxHashSet::default();
                };
                let globs = &fspy.output_negative_globs;
                paths
                    .iter()
                    .filter(|path| {
                        let excluded = if are_folders {
                            globs.is_match_dir(path.as_str())
                        } else {
                            globs.is_match(path.as_str())
                        };
                        !excluded && !is_ignored(path, ignored_output_rels)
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
                // A written path that is a folder, from opening it with write
                // access, is matched as a file, but the archive skips folders.
                path_writes: if metadata.output_config.includes_auto {
                    filter_outputs(rebuildable.written(), false)
                } else {
                    FxHashSet::default()
                },
                empty_folders: filter_outputs(rebuildable.empty_folders(), true),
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

/// Whether `globs` match `path`, a path the task read, as what it is under
/// `workspace_root` after the run: a folder as a folder, and a file or symlink
/// as a file, wherever the symlink leads, as the glob walk and folder listings
/// match. So `dist/**` matches a folder `dist` but not a file named `dist`.
/// fspy doesn't record which a read path is, so it is looked up, and only when
/// that changes the answer. A path that is gone is matched as a folder, so a
/// folder the task deleted, as a clean step deletes `dist`, stays excluded.
#[cfg(fspy)]
fn matches_on_disk(
    globs: &PathGlobSet,
    path: &RelativePath,
    workspace_root: &AbsolutePath,
) -> bool {
    let as_file = globs.is_match(path.as_str());
    let as_folder = globs.is_match_dir(path.as_str());
    if as_file == as_folder {
        return as_file;
    }
    match std::fs::symlink_metadata(workspace_root.join(path)) {
        Ok(meta) if !meta.is_dir() => as_file,
        _ => as_folder,
    }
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
/// - Positive output globs (always, if configured)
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
    cache_metadata: &CacheMetadata,
    tracking: Option<&TrackingOutcome>,
    workspace_root: &AbsolutePath,
    cache_dir: &AbsolutePath,
) -> anyhow::Result<Option<Str>> {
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
                    .filter(|dir| positive_globs.is_match_dir(dir.as_str()))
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

    if output_files.is_empty() && output_folders.is_empty() {
        return Ok(None);
    }

    let mut sorted_files: Vec<RelativePathBuf> = output_files.into_iter().collect();
    sorted_files.sort();
    output_folders.sort();

    let archive_name: Str = vt_str::format!("{}.tar.zst", uuid::Uuid::new_v4());
    let archive_path = cache_dir.join(archive_name.as_str());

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
    use std::sync::Arc;

    use rustc_hash::FxHashSet;
    use vt_path::{AbsolutePath, RelativePathBuf};

    use super::normalize_ignored_paths;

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

    #[cfg(fspy)]
    #[test]
    fn exclusions_match_a_path_as_what_it_is_on_disk() {
        use vt_glob::path::PathGlobSet;
        use vt_path::AbsolutePathBuf;

        use super::matches_on_disk;

        let tmp = tempfile::TempDir::new().unwrap();
        let root = AbsolutePathBuf::new(tmp.path().to_path_buf()).unwrap();
        std::fs::create_dir(root.join("folder").as_path()).unwrap();
        std::fs::write(root.join("file").as_path(), "x").unwrap();
        #[cfg(unix)]
        std::os::unix::fs::symlink("folder", root.join("link").as_path()).unwrap();
        #[cfg(windows)]
        std::os::windows::fs::symlink_dir("folder", root.join("link").as_path()).unwrap();

        let globs = PathGlobSet::new(["folder/**", "file/**", "link/**", "gone/**"]).unwrap();
        let matches =
            |path: &str| matches_on_disk(&globs, &RelativePathBuf::new(path).unwrap(), &root);
        assert!(matches("folder"));
        assert!(matches("folder/a.js"));
        // A file or a symlink isn't in the folder a pattern names.
        assert!(!matches("file"));
        assert!(!matches("link"));
        assert!(matches("link/a.js"));
        assert!(matches("gone"));
        assert!(!matches("other"));

        // These match only what is in the folder, so the folder is left in.
        let globs = PathGlobSet::new(["folder/*"]).unwrap();
        assert!(!matches_on_disk(&globs, &RelativePathBuf::new("folder").unwrap(), &root));
    }
}
