//! Post-run fingerprinting for execution caching.
//!
//! This module provides types and functions for creating and validating
//! fingerprints of file system state after task execution.

use std::{
    collections::{BTreeMap, BTreeSet},
    ffi::OsStr,
    fs::File,
    io::{self, BufRead},
    sync::{Arc, Mutex, PoisonError},
    time::Instant,
};

use rayon::iter::{IntoParallelRefIterator, ParallelIterator};
use rustc_hash::{FxHashMap, FxHashSet};
use serde::{Deserialize, Serialize};
use vt_casefold::EnvName;
use vt_glob::path::PathGlobSet;
use vt_path::{AbsolutePath, RelativePath, RelativePathBuf};
use vt_plan::cache_metadata::EnvValueHash;
use vt_str::Str;
use wincode::{SchemaRead, SchemaWrite};

use super::{ignored_paths::IgnoredDirEntries, rebuildable::Rebuildable};
use crate::{
    collections::HashMap,
    session::cache::{Change, EnvMismatch, EnvSource, FileCheck, InputChangeKind},
};

#[derive(
    SchemaWrite, SchemaRead, Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize,
)]
pub enum TrackedEnvQuery {
    Glob(Str),
    Prefix(Str),
}

/// Path read access info
#[derive(Debug, Clone, Copy)]
pub struct PathRead {
    pub read_dir_entries: bool,
}

/// The fingerprints of the paths that one cache lookup read under a
/// workspace root, each read once. The candidate selectors of a lookup share
/// most of their paths, the results it checks name the same self-written
/// paths, and the reason for a miss checks the last run's paths, which are
/// mostly the same ones.
///
/// The files that the task's input globs match are hashed before the lookup
/// starts. The table takes those hashes as they are, so a file that a glob
/// matches and that a selector or a result names too is hashed once.
///
/// The table is good for one lookup: the task may write a path it read, and
/// so may the tasks that run next to it.
#[derive(Debug, Default)]
pub struct SeenPaths {
    /// The content hashes of the files that the input globs match, by path,
    /// as `glob::compute_globbed_inputs` gives them.
    hashed: Arc<BTreeMap<RelativePathBuf, u64>>,
    /// By path and by whether a folder's entries are read, before any entry
    /// is left out of a listing.
    seen: Mutex<FxHashMap<(RelativePathBuf, bool), PathFingerprint>>,
}

impl SeenPaths {
    /// A table for a lookup whose input globs matched the files `hashed`
    /// under the workspace root, each with its content hash.
    #[must_use]
    pub fn with_hashed(hashed: Arc<BTreeMap<RelativePathBuf, u64>>) -> Self {
        Self { hashed, seen: Mutex::default() }
    }

    /// The fingerprint of `relative_path` under `root`, as
    /// [`fingerprint_path`] gives it the first time the table is asked.
    ///
    /// # Errors
    ///
    /// Returns an error if the path can't be fingerprinted.
    pub fn fingerprint(
        &self,
        root: &AbsolutePath,
        relative_path: &RelativePathBuf,
        path_read: PathRead,
    ) -> anyhow::Result<PathFingerprint> {
        // A glob matches files alone, and both hash a file's content the
        // same way.
        if let Some(hash) = self.hashed.get(relative_path) {
            return Ok(PathFingerprint::FileContentHash(*hash));
        }
        let key = (relative_path.clone(), path_read.read_dir_entries);
        let seen = self.seen.lock().unwrap_or_else(PoisonError::into_inner).get(&key).cloned();
        if let Some(seen) = seen {
            return Ok(seen);
        }
        // Two threads may read one path at once. Both get what is there.
        let full_path = Arc::<AbsolutePath>::from(root.join(relative_path));
        let fingerprint = fingerprint_path(&full_path, path_read)?;
        self.seen.lock().unwrap_or_else(PoisonError::into_inner).insert(key, fingerprint.clone());
        Ok(fingerprint)
    }
}

/// Post-run fingerprint capturing file state after execution.
/// Used to validate whether cached outputs are still valid.
#[derive(SchemaWrite, SchemaRead, Debug, Default, Serialize)]
pub struct PostRunFingerprint {
    /// Paths inferred from fspy during execution, fingerprinted as the task
    /// left them. Only populated when `input_config.includes_auto` is true.
    pub inferred_inputs: HashMap<RelativePathBuf, InferredInput>,

    /// Env vars observed via runner-aware IPC `getEnv` with `tracked: true`.
    /// Key is the env name; value is the env value hash at execution time, or
    /// `None` if unset. Validated at cache lookup against the same plan env
    /// context that served the original request.
    pub tracked_envs: BTreeMap<Str, Option<EnvValueHash>>,

    /// Bulk env queries (`getEnvs`) made with `tracked: true`.
    /// Outer key is the query, inner map is the match-set at execution time
    /// (name -> value hash). Validated at cache lookup by re-matching against
    /// the current env context and comparing the resulting set.
    ///
    /// Non-UTF-8 env names are never matched, saved, or treated as errors:
    /// they are not returned to the client, so their existence cannot affect
    /// task behavior. Values are stricter. A matched env must have a UTF-8
    /// value; the JS client errors when querying a matched non-UTF-8 value,
    /// and cache-hit validation treats a currently matched non-UTF-8 value as
    /// a changed mismatch so stale cached output is not replayed.
    pub tracked_env_queries: BTreeMap<TrackedEnvQuery, BTreeMap<Str, EnvValueHash>>,
}

/// A path the task read, as the task left it.
#[derive(SchemaWrite, SchemaRead, PartialEq, Eq, Debug, Clone, Serialize, Deserialize)]
pub struct InferredInput {
    pub fingerprint: PathFingerprint,
    /// The task wrote the path, so a later run may find it missing, as on a
    /// clean checkout. A path that is there must still match `fingerprint`.
    pub may_be_missing: bool,
}

/// Fingerprint for a single path (file or directory)
#[derive(SchemaWrite, SchemaRead, PartialEq, Eq, Debug, Clone, Serialize, Deserialize)]
pub enum PathFingerprint {
    /// Path was not found when fingerprinting
    NotFound,
    /// File content hash using `xxHash3_64`
    FileContentHash(u64),
    /// Directory with optional entry listing.
    /// `Folder(None)` means the directory was opened but entries were not read
    /// (e.g., for `openat` calls).
    /// `Folder(Some(_))` contains the directory entries.
    Folder(Option<DirListing>),
}

/// The entries of a listed directory.
#[derive(SchemaWrite, SchemaRead, PartialEq, Eq, Debug, Clone, Serialize, Deserialize)]
pub struct DirListing {
    /// The entries sorted by name, without those in `ignored_entries`,
    /// built-in ignored paths (see [`super::ignored_paths`]), and those the
    /// input negative globs exclude.
    pub entries: BTreeMap<Str, DirEntryKind>,
    /// Names left out of `entries` that a later run may find missing or
    /// present: the entries the task can rebuild, and those that
    /// tool-reported `ignoreInput` paths name, whether or not they were there
    /// after the run. They're left out of the current listing before
    /// comparing, along with built-in ignored paths and the entries the input
    /// negative globs exclude, which aren't recorded: the built-in rules are
    /// fixed and the globs are part of the cache key, so validation has the
    /// same ones.
    pub ignored_entries: BTreeSet<Str>,
}

/// Kind of directory entry
#[derive(SchemaWrite, SchemaRead, PartialEq, Eq, Debug, Clone, Serialize, Deserialize)]
pub enum DirEntryKind {
    File,
    Dir,
    Symlink,
}

impl PostRunFingerprint {
    /// Creates a new fingerprint from path accesses after task execution.
    ///
    /// Input negative globs and tool-reported `ignoreInput` paths have
    /// already been applied to `inferred_path_reads` (see
    /// `cache_update::observe_fspy`). Paths already present in
    /// `globbed_inputs` are skipped — they are already tracked by the prerun
    /// glob fingerprint. Empty folders the task made and folders holding only
    /// what the task can rebuild are skipped too: a hit restores them if
    /// they're among the task's outputs. Every other path is fingerprinted as
    /// the task left it, including a file the task rewrote, except that a
    /// folder listing leaves out the entries the task can rebuild and those
    /// that `input_negative_globs` or `ignored_inputs` exclude, and records
    /// the names validation can't tell from the globs (see [`DirListing`]).
    ///
    /// # Arguments
    /// * `inferred_path_reads` - Map of paths that were read during execution (from fspy)
    /// * `rebuildable` - What the task can rebuild, so a later run may find it missing
    /// * `input_negative_globs` - The input negative globs, which also exclude listing entries
    /// * `ignored_inputs` - Tool-reported `ignoreInput` paths, which also exclude listing entries
    /// * `base_dir` - Workspace root for resolving relative paths
    /// * `cache_root` - Workspace-relative task cache root, left out of listings
    /// * `globbed_inputs` - Prerun glob fingerprint; paths here are skipped
    /// * `tracked_envs` - Tool-requested env vars (name -> value hash), validated on lookup
    /// * `tracked_env_queries` - Tool-requested bulk env queries (query -> match-set hashes)
    #[expect(
        clippy::too_many_arguments,
        reason = "listing entries need the input exclusions next to the run's records"
    )]
    #[tracing::instrument(level = "debug", skip_all, name = "create_post_run_fingerprint")]
    pub fn create(
        inferred_path_reads: &HashMap<RelativePathBuf, PathRead>,
        rebuildable: &Rebuildable,
        input_negative_globs: &PathGlobSet<'_>,
        ignored_inputs: &FxHashSet<RelativePathBuf>,
        base_dir: &AbsolutePath,
        cache_root: Option<&RelativePath>,
        globbed_inputs: &BTreeMap<RelativePathBuf, u64>,
        tracked_envs: BTreeMap<Str, Option<EnvValueHash>>,
        tracked_env_queries: BTreeMap<TrackedEnvQuery, BTreeMap<Str, EnvValueHash>>,
    ) -> anyhow::Result<Self> {
        let start = Instant::now();
        // Rayon's threads don't run in this thread's span, so the per-input
        // events name it as their parent, which keeps them under the task.
        let span = tracing::Span::current();
        let inferred_inputs = inferred_path_reads
            .par_iter()
            .filter(|(path, _)| {
                !globbed_inputs.contains_key(*path) && !rebuildable.is_rebuildable_folder(path)
            })
            .map(|(relative_path, path_read)| {
                let full_path = Arc::<AbsolutePath>::from(base_dir.join(relative_path));
                let mut fingerprint = fingerprint_path(&full_path, *path_read)?;
                tracing::trace!(
                    parent: &span,
                    path = relative_path.as_str(),
                    "fingerprinted an inferred input"
                );
                if let PathFingerprint::Folder(Some(listing)) = &mut fingerprint {
                    if !rebuildable.is_empty() {
                        let DirListing { entries, ignored_entries } = listing;
                        entries.retain(|name, kind| {
                            let is_dir = matches!(kind, DirEntryKind::Dir);
                            let ignored =
                                rebuildable.is_rebuildable_entry(relative_path, name, is_dir);
                            if ignored {
                                ignored_entries.insert(name.clone());
                            }
                            !ignored
                        });
                    }
                    listing
                        .ignored_entries
                        .extend(ignored_input_names(relative_path, ignored_inputs));
                    leave_out_excluded_entries(
                        listing,
                        relative_path,
                        input_negative_globs,
                        cache_root,
                    );
                }
                let may_be_missing =
                    rebuildable.may_be_missing(relative_path, &fingerprint, base_dir);
                Ok((relative_path.clone(), InferredInput { fingerprint, may_be_missing }))
            })
            .collect::<anyhow::Result<HashMap<_, _>>>()?;
        tracing::debug!(
            reads = inferred_path_reads.len(),
            inputs = inferred_inputs.len(),
            elapsed = ?start.elapsed(),
            "created the post-run fingerprint"
        );

        Ok(Self { inferred_inputs, tracked_envs, tracked_env_queries })
    }

    /// What checking the inferred inputs against the filesystem found, one
    /// result per change, or per input or folder entry that can't be checked:
    /// with [`FileCheck::First`], the first one found, and with
    /// [`FileCheck::All`], every one, listing every entry added to or removed
    /// from a listed folder. The inputs are checked in parallel, so when
    /// several changed, which one is found first isn't defined. `input_negative_globs` are the
    /// task's input negative globs, part of the cache key and so the same as
    /// when the fingerprint was created. `cache_root` is the workspace-relative
    /// task cache root, left out of listings alongside other built-in ignored
    /// paths. `seen` holds the paths the lookup read under `base_dir`
    /// already: the check takes their fingerprints from it and adds the ones
    /// it reads.
    #[tracing::instrument(level = "debug", skip_all)]
    pub fn input_changes(
        &self,
        base_dir: &AbsolutePath,
        input_negative_globs: &PathGlobSet<'_>,
        cache_root: Option<&RelativePath>,
        file_check: FileCheck,
        seen: &SeenPaths,
    ) -> Vec<anyhow::Result<Change>> {
        self.changes_of(base_dir, input_negative_globs, cache_root, file_check, seen, |_| true)
    }

    /// As [`Self::input_changes`], for the inputs the task wrote and then
    /// read alone. A selector leaves them out, so a result found through one
    /// still has to pass this check. The results under one strong
    /// fingerprint, one for each state of the envs the task's tools asked
    /// for, mostly name the same ones, and `seen` has each read once for the
    /// lookup.
    #[tracing::instrument(level = "debug", skip_all)]
    pub fn self_written_changes(
        &self,
        base_dir: &AbsolutePath,
        input_negative_globs: &PathGlobSet<'_>,
        cache_root: Option<&RelativePath>,
        file_check: FileCheck,
        seen: &SeenPaths,
    ) -> Vec<anyhow::Result<Change>> {
        if !self.inferred_inputs.values().any(|input| input.may_be_missing) {
            return Vec::new();
        }
        self.changes_of(base_dir, input_negative_globs, cache_root, file_check, seen, |input| {
            input.may_be_missing
        })
    }

    /// The changes of the inferred inputs that `checks` selects.
    fn changes_of(
        &self,
        base_dir: &AbsolutePath,
        input_negative_globs: &PathGlobSet<'_>,
        cache_root: Option<&RelativePath>,
        file_check: FileCheck,
        seen: &SeenPaths,
        checks: impl Fn(&InferredInput) -> bool + Sync,
    ) -> Vec<anyhow::Result<Change>> {
        let start = Instant::now();
        // As in `create`, the per-input events name this span as their parent.
        let span = tracing::Span::current();
        // At most `limit` changes of one input.
        let check_input = |(input_relative_path, input): (&RelativePathBuf, &InferredInput),
                           limit: usize|
         -> Vec<anyhow::Result<Change>> {
            if !checks(input) {
                return Vec::new();
            }
            let InferredInput { fingerprint: path_fingerprint, may_be_missing } = input;
            let path_read = PathRead {
                read_dir_entries: matches!(path_fingerprint, PathFingerprint::Folder(Some(_))),
            };
            let mut current_path_fingerprint =
                match seen.fingerprint(base_dir, input_relative_path, path_read) {
                    Ok(ok) => ok,
                    Err(err) => return vec![Err(err)],
                };
            // The ignored entries may be missing or present, so the current
            // listing records and leaves out the same names, built-in ignored
            // paths, and the entries the input negative globs exclude.
            if let (PathFingerprint::Folder(Some(stored)), PathFingerprint::Folder(Some(current))) =
                (path_fingerprint, &mut current_path_fingerprint)
            {
                current.ignored_entries.clone_from(&stored.ignored_entries);
                leave_out_excluded_entries(
                    current,
                    input_relative_path,
                    input_negative_globs,
                    cache_root,
                );
            }
            let unchanged = path_fingerprint == &current_path_fingerprint
                || (*may_be_missing && current_path_fingerprint == PathFingerprint::NotFound);
            tracing::trace!(
                parent: &span,
                path = input_relative_path.as_str(),
                unchanged,
                "validated an inferred input"
            );
            if unchanged {
                return Vec::new();
            }
            determine_change_kinds(path_fingerprint, &current_path_fingerprint)
                .into_iter()
                .take(limit)
                .map(|(kind, entry_name)| {
                    let path = if let Some(name) = entry_name {
                        // For folder changes, build `dir/entry` path
                        input_relative_path
                            .as_relative_path()
                            .join(RelativePathBuf::new(name.as_str())?)
                    } else {
                        input_relative_path.clone()
                    };
                    Ok(Change::File { kind, path })
                })
                .collect()
        };
        let changes: Vec<_> = match file_check {
            FileCheck::First => self
                .inferred_inputs
                .par_iter()
                .find_map_any(|input| check_input(input, 1).pop())
                .into_iter()
                .collect(),
            FileCheck::All | FileCheck::AllAndBaseline => self
                .inferred_inputs
                .par_iter()
                .flat_map_iter(|input| check_input(input, usize::MAX))
                .collect(),
        };
        tracing::debug!(
            inputs = self.inferred_inputs.len(),
            valid = changes.is_empty(),
            elapsed = ?start.elapsed(),
            "validated the inferred inputs"
        );
        changes
    }

    /// Every tracked env var and tracked query match that differs from the
    /// unfiltered env context used by runner-aware IPC, one result per change,
    /// or per env or query that can't be compared, so one that can't doesn't
    /// hide the others' changes. `unfiltered_envs` must be the same plan env
    /// context that served the original `getEnv` request, not the filtered
    /// env passed to the spawned process.
    ///
    /// A tracked env that's currently present but can't be represented as
    /// UTF-8 is an error; treating that value as unset would make cache
    /// validation unsound.
    pub fn env_changes(
        &self,
        unfiltered_envs: &FxHashMap<EnvName<Arc<OsStr>>, Arc<OsStr>>,
    ) -> Vec<anyhow::Result<Change>> {
        let mut checked = Vec::new();
        for (name, stored_value) in &self.tracked_envs {
            let current_value = unfiltered_envs
                .get(EnvName::from_ref(OsStr::new(name.as_str())))
                .map(|value| {
                    let value_str = value.to_str().ok_or_else(|| {
                        anyhow::anyhow!("tracked env value for {name} is not valid UTF-8")
                    })?;
                    Ok::<_, anyhow::Error>(EnvValueHash::new(value_str))
                })
                .transpose();
            match current_value {
                Ok(current_value) => checked.extend(
                    EnvMismatch::compare(name, stored_value.as_ref(), current_value.as_ref())
                        .map(Ok),
                ),
                Err(err) => checked.push(Err(err)),
            }
        }

        for (query, stored_matches) in &self.tracked_env_queries {
            match match_env_query(query, unfiltered_envs) {
                Ok(current_matches) => checked.extend(
                    env_query_mismatches(stored_matches, &current_matches).into_iter().map(Ok),
                ),
                Err(err) => checked.push(Err(err)),
            }
        }

        checked
            .into_iter()
            .map(|mismatch| {
                mismatch.map(|mismatch| Change::Env { mismatch, source: EnvSource::Tracked })
            })
            .collect()
    }
}

/// Build the current match-set for `query` by enumerating the given env
/// snapshot and keeping matching UTF-8 names.
fn match_env_query(
    query: &TrackedEnvQuery,
    envs: &FxHashMap<EnvName<Arc<OsStr>>, Arc<OsStr>>,
) -> anyhow::Result<EnvQueryMatches> {
    Ok(match query {
        TrackedEnvQuery::Glob(pattern) => {
            let glob = vt_glob::env::EnvGlob::new(pattern.as_str())?;
            collect_matching_envs(envs, |name| glob.is_match(name))
        }
        TrackedEnvQuery::Prefix(prefix) => {
            collect_matching_envs(envs, |name| EnvName::from_ref(name).starts_with(prefix.as_str()))
        }
    })
}

fn collect_matching_envs(
    envs: &FxHashMap<EnvName<Arc<OsStr>>, Arc<OsStr>>,
    is_match: impl Fn(&str) -> bool,
) -> EnvQueryMatches {
    let mut matches = EnvQueryMatches::default();
    for (name, value) in envs {
        let Some(name_str) = name.inner().to_str() else {
            continue;
        };
        if !is_match(name_str) {
            continue;
        }
        if let Some(value_str) = value.to_str() {
            matches.values.insert(Str::from(name_str), EnvValueHash::new(value_str));
        } else {
            matches.non_utf8_values.insert(Str::from(name_str));
        }
    }
    matches
}

/// The envs a tracked query matches now.
#[derive(Default)]
struct EnvQueryMatches {
    /// The matched envs with UTF-8 values.
    values: BTreeMap<Str, EnvValueHash>,
    /// The matched envs whose values aren't UTF-8. The JS client errors when
    /// it queries such a value, so each one is a change, which keeps a stale
    /// cache entry from being replayed.
    non_utf8_values: BTreeSet<Str>,
}

/// Every difference between the stored match-set of a tracked env query and
/// the current one, in env-name order, after the envs whose values aren't
/// UTF-8.
fn env_query_mismatches(
    stored: &BTreeMap<Str, EnvValueHash>,
    current: &EnvQueryMatches,
) -> Vec<EnvMismatch> {
    let mut mismatches: Vec<EnvMismatch> = current
        .non_utf8_values
        .iter()
        .map(|name| EnvMismatch::Changed { name: name.clone() })
        .collect();
    mismatches.extend(
        EnvMismatch::diff(stored, &current.values)
            .filter(|mismatch| !current.non_utf8_values.contains(mismatch.name())),
    );
    mismatches
}

/// Determine the kinds of change between two differing path fingerprints.
/// Caller guarantees `stored != current`.
///
/// Returns `(kind, entry_name)` pairs, never empty, where `entry_name` is
/// `Some` for folder changes when a specific added or removed entry can be
/// identified. A folder's changes are in entry-name order.
fn determine_change_kinds<'a>(
    stored: &'a PathFingerprint,
    current: &'a PathFingerprint,
) -> Vec<(InputChangeKind, Option<&'a Str>)> {
    match (stored, current) {
        (PathFingerprint::NotFound, _) => vec![(InputChangeKind::Added, None)],
        (_, PathFingerprint::NotFound) => vec![(InputChangeKind::Removed, None)],
        (PathFingerprint::FileContentHash(_), PathFingerprint::FileContentHash(_)) => {
            vec![(InputChangeKind::ContentModified, None)]
        }
        (PathFingerprint::Folder(old), PathFingerprint::Folder(new)) => {
            determine_folder_change_kinds(old.as_ref(), new.as_ref())
        }
        // Type changed (file ↔ folder)
        _ => vec![(InputChangeKind::Added, None)],
    }
}

/// Determine which entries of a folder were added or removed by comparing
/// entries. Both maps are `BTreeMap` so we iterate them in sorted lockstep.
/// Returns each added or removed entry's name, or the folder itself as added
/// if no entry can be identified.
fn determine_folder_change_kinds<'a>(
    old: Option<&'a DirListing>,
    new: Option<&'a DirListing>,
) -> Vec<(InputChangeKind, Option<&'a Str>)> {
    let (Some(old_listing), Some(new_listing)) = (old, new) else {
        return vec![(InputChangeKind::Added, None)];
    };

    let mut changes = Vec::new();
    let mut old_iter = old_listing.entries.iter();
    let mut new_iter = new_listing.entries.iter();
    let mut o = old_iter.next();
    let mut n = new_iter.next();

    loop {
        match (o, n) {
            (None, None) => break,
            (Some((name, _)), None) => {
                changes.push((InputChangeKind::Removed, Some(name)));
                o = old_iter.next();
            }
            (None, Some((name, _))) => {
                changes.push((InputChangeKind::Added, Some(name)));
                n = new_iter.next();
            }
            (Some((ok, ov)), Some((nk, nv))) => match ok.cmp(nk) {
                std::cmp::Ordering::Equal => {
                    if ov != nv {
                        changes.push((InputChangeKind::Added, Some(ok)));
                    }
                    o = old_iter.next();
                    n = new_iter.next();
                }
                std::cmp::Ordering::Less => {
                    changes.push((InputChangeKind::Removed, Some(ok)));
                    o = old_iter.next();
                }
                std::cmp::Ordering::Greater => {
                    changes.push((InputChangeKind::Added, Some(nk)));
                    n = new_iter.next();
                }
            },
        }
    }
    if changes.is_empty() {
        changes.push((InputChangeKind::Added, None));
    }
    changes
}

/// The names of the entries of the folder `dir` that `ignored_inputs`,
/// tool-reported `ignoreInput` paths, cover, whether or not they're there. A
/// path covers itself and everything under it, but a listed folder is never
/// covered, since covered reads are left out, so an entry of `dir` is covered
/// only by a path naming it.
fn ignored_input_names<'a>(
    dir: &'a RelativePath,
    ignored_inputs: &'a FxHashSet<RelativePathBuf>,
) -> impl Iterator<Item = Str> + 'a {
    ignored_inputs.iter().filter(move |path| path.parent() == Some(dir)).map(|path| {
        let path = path.as_str();
        Str::from(path.rsplit_once('/').map_or(path, |(_, name)| name))
    })
}

/// Leaves out of `listing`, a listing of the folder `dir`, built-in ignored
/// paths (see [`super::ignored_paths`]), the entries named in its
/// `ignored_entries`, and those whose path `input_negative_globs` match. A
/// folder entry is matched by its own path: `build/**` matches the `build`
/// folder itself, since `**` matches zero or more components, so it leaves out
/// the entry, while `build/*` or `build/**/*.js` exclude only what is in the
/// folder and leave the entry in.
pub(super) fn leave_out_excluded_entries(
    listing: &mut DirListing,
    dir: &RelativePath,
    input_negative_globs: &PathGlobSet<'_>,
    cache_root: Option<&RelativePath>,
) {
    let DirListing { entries, ignored_entries } = listing;
    let built_in = IgnoredDirEntries::for_dir(dir, cache_root);
    if !built_in.has_non_ds_store_rules()
        && ignored_entries.is_empty()
        && input_negative_globs.is_empty()
    {
        return;
    }
    entries.retain(|name, _| {
        !built_in.is_ignored(name.as_str())
            && !ignored_entries.contains(name)
            && (input_negative_globs.is_empty()
                || !RelativePathBuf::new(name.as_str())
                    .is_ok_and(|name| input_negative_globs.is_match(dir.join(name))))
    });
}

/// Check if a directory entry should be ignored in fingerprinting
const fn should_ignore_entry(name: &[u8]) -> bool {
    matches!(name, b"." | b".." | b".DS_Store")
}

/// Fingerprint a single path
pub fn fingerprint_path(
    path: &Arc<AbsolutePath>,
    path_read: PathRead,
) -> anyhow::Result<PathFingerprint> {
    let std_path = path.as_path();

    let file = match File::open(std_path) {
        Ok(file) => file,
        Err(err) => {
            // On Windows, File::open fails specifically for directories with PermissionDenied
            #[cfg(windows)]
            {
                if err.kind() == io::ErrorKind::PermissionDenied {
                    // This might be a directory - try reading it as such
                    return process_directory(std_path, path_read);
                }
                // On Windows, paths with trailing backslash (from joining empty path)
                // fail with NotFound (error code 3). Try as directory in this case.
                if err.raw_os_error() == Some(3) && std_path.to_string_lossy().ends_with('\\') {
                    return process_directory(std_path, path_read);
                }
            }
            if err.kind() != io::ErrorKind::NotFound {
                tracing::trace!(
                    "Uncommon error when opening {} for fingerprinting: {}",
                    std_path.display(),
                    err
                );
            }
            // Treat all open errors as NotFound for fingerprinting purposes
            return Ok(PathFingerprint::NotFound);
        }
    };

    let mut reader = io::BufReader::new(file);
    if let Err(io_err) = reader.fill_buf() {
        if io_err.kind() != io::ErrorKind::IsADirectory {
            return Err(io_err.into());
        }
        // Is a directory on Unix - use the optimized nix implementation
        #[cfg(unix)]
        {
            return process_directory_unix(reader.get_ref(), path_read);
        }
        #[cfg(windows)]
        {
            return process_directory(std_path, path_read);
        }
    }
    Ok(PathFingerprint::FileContentHash(super::hash::hash_file_content(path, reader)?))
}

/// Process a directory on Windows using `std::fs::read_dir`
#[cfg(windows)]
#[expect(clippy::disallowed_types, reason = "Windows fallback uses std::path::Path directly")]
fn process_directory(
    path: &std::path::Path,
    path_read: PathRead,
) -> anyhow::Result<PathFingerprint> {
    if !path_read.read_dir_entries {
        return Ok(PathFingerprint::Folder(None));
    }

    let mut entries = BTreeMap::new();
    for entry in std::fs::read_dir(path)? {
        let entry = entry?;
        let name = entry.file_name();
        let name_bytes = name.as_encoded_bytes();

        if should_ignore_entry(name_bytes) {
            continue;
        }

        let file_type = entry.file_type()?;
        let kind = if file_type.is_file() {
            DirEntryKind::File
        } else if file_type.is_dir() {
            DirEntryKind::Dir
        } else {
            DirEntryKind::Symlink
        };

        let name_str = name.to_string_lossy();
        entries.insert(Str::from(name_str.as_ref()), kind);
    }

    Ok(PathFingerprint::Folder(Some(DirListing { entries, ignored_entries: BTreeSet::new() })))
}

/// Process a directory on Unix using nix for efficiency
#[cfg(unix)]
fn process_directory_unix(file: &File, path_read: PathRead) -> anyhow::Result<PathFingerprint> {
    use std::os::fd::AsFd;

    if !path_read.read_dir_entries {
        return Ok(PathFingerprint::Folder(None));
    }

    let fd = file.as_fd();
    let mut dir = nix::dir::Dir::from_fd(fd.try_clone_to_owned()?)?;

    let mut entries = BTreeMap::new();
    for entry in dir.iter() {
        let entry = entry?;
        let name = entry.file_name().to_bytes();

        if should_ignore_entry(name) {
            continue;
        }

        let kind = match entry.file_type() {
            Some(nix::dir::Type::Directory) => DirEntryKind::Dir,
            Some(nix::dir::Type::Symlink) => DirEntryKind::Symlink,
            // Treat files and other types as files for fingerprinting
            Some(_) => DirEntryKind::File,
            // The file system doesn't report entry types: stat the entry
            // without following a symlink, as std does, so this agrees with
            // `Rebuildable`'s folder climb.
            None => {
                use nix::{
                    fcntl::AtFlags,
                    sys::stat::{SFlag, fstatat},
                };

                let stat = fstatat(fd, entry.file_name(), AtFlags::AT_SYMLINK_NOFOLLOW)?;
                let file_type = SFlag::from_bits_truncate(stat.st_mode) & SFlag::S_IFMT;
                if file_type == SFlag::S_IFDIR {
                    DirEntryKind::Dir
                } else if file_type == SFlag::S_IFLNK {
                    DirEntryKind::Symlink
                } else {
                    DirEntryKind::File
                }
            }
        };

        #[expect(
            clippy::disallowed_types,
            reason = "from_utf8_lossy returns Cow referencing String"
        )]
        let name_str = String::from_utf8_lossy(name);
        entries.insert(Str::from(name_str.as_ref()), kind);
    }

    Ok(PathFingerprint::Folder(Some(DirListing { entries, ignored_entries: BTreeSet::new() })))
}

#[cfg(test)]
mod tests {
    use std::ffi::{OsStr, OsString};

    use rustc_hash::FxHashSet;
    use vt_path::AbsolutePathBuf;

    use super::*;

    /// The tracked envs' changes, or the first env that can't be compared.
    fn env_changes(
        fingerprint: &PostRunFingerprint,
        unfiltered_envs: &FxHashMap<EnvName<Arc<OsStr>>, Arc<OsStr>>,
    ) -> anyhow::Result<Vec<Change>> {
        fingerprint.env_changes(unfiltered_envs).into_iter().collect()
    }
    #[cfg(unix)]
    fn non_utf8_os_string() -> OsString {
        use std::os::unix::ffi::OsStringExt;

        OsString::from_vec(vec![0xFF])
    }

    #[cfg(windows)]
    fn non_utf8_os_string() -> OsString {
        use std::os::windows::ffi::OsStringExt;

        OsString::from_wide(&[0xD800])
    }

    /// A listed folder reports every entry added or removed, in name order.
    #[test]
    fn folder_changes_name_every_added_and_removed_entry() {
        let listing = |names: &[&str]| DirListing {
            entries: names.iter().map(|name| (Str::from(*name), DirEntryKind::File)).collect(),
            ignored_entries: BTreeSet::new(),
        };
        let (old, new) = (listing(&["a", "b"]), listing(&["b", "c", "d"]));
        let changes: Vec<(InputChangeKind, Option<&str>)> =
            determine_folder_change_kinds(Some(&old), Some(&new))
                .into_iter()
                .map(|(kind, name)| (kind, name.map(Str::as_str)))
                .collect();
        assert_eq!(
            changes,
            [
                (InputChangeKind::Removed, Some("a")),
                (InputChangeKind::Added, Some("c")),
                (InputChangeKind::Added, Some("d")),
            ]
        );
    }

    #[test]
    fn validate_errors_on_current_non_utf8_tracked_env_value() {
        let mut tracked_envs = BTreeMap::new();
        tracked_envs.insert(Str::from("PROBE_ENV"), None);
        let fingerprint = PostRunFingerprint { tracked_envs, ..PostRunFingerprint::default() };

        let mut unfiltered_envs = FxHashMap::default();
        unfiltered_envs.insert(
            EnvName::new(Arc::<OsStr>::from(OsStr::new("PROBE_ENV"))),
            Arc::<OsStr>::from(non_utf8_os_string()),
        );

        let err = env_changes(&fingerprint, &unfiltered_envs)
            .expect_err("non-UTF-8 tracked env values must error");

        assert!(err.to_string().contains("tracked env value for PROBE_ENV is not valid UTF-8"));
    }

    #[test]
    fn validate_reports_current_non_utf8_tracked_env_glob_value_as_changed() {
        let mut tracked_env_queries = BTreeMap::new();
        tracked_env_queries.insert(TrackedEnvQuery::Glob(Str::from("PROBE_*")), BTreeMap::new());
        let fingerprint =
            PostRunFingerprint { tracked_env_queries, ..PostRunFingerprint::default() };

        let mut unfiltered_envs = FxHashMap::default();
        unfiltered_envs.insert(
            EnvName::new(Arc::<OsStr>::from(OsStr::new("PROBE_BAD"))),
            Arc::<OsStr>::from(non_utf8_os_string()),
        );

        let changes = env_changes(&fingerprint, &unfiltered_envs).expect("validation succeeds");

        match changes.as_slice() {
            [
                Change::Env { mismatch: EnvMismatch::Changed { name }, source: EnvSource::Tracked },
            ] => assert_eq!(name.as_str(), "PROBE_BAD"),
            other => panic!("expected changed tracked env query mismatch, got {other:?}"),
        }
    }

    #[test]
    fn validate_tracked_env_prefix_treats_star_literally() {
        let mut tracked_env_queries = BTreeMap::new();
        let mut stored_matches = BTreeMap::new();
        stored_matches.insert(Str::from("PROBE_*A"), EnvValueHash::new("literal"));
        tracked_env_queries.insert(TrackedEnvQuery::Prefix(Str::from("PROBE_*")), stored_matches);
        let fingerprint =
            PostRunFingerprint { tracked_env_queries, ..PostRunFingerprint::default() };

        let mut unfiltered_envs = FxHashMap::default();
        unfiltered_envs.insert(
            EnvName::new(Arc::<OsStr>::from(OsStr::new("PROBE_*A"))),
            Arc::<OsStr>::from(OsStr::new("literal")),
        );
        unfiltered_envs.insert(
            EnvName::new(Arc::<OsStr>::from(OsStr::new("PROBE_XA"))),
            Arc::<OsStr>::from(OsStr::new("wildcard if interpreted as glob")),
        );

        let changes = env_changes(&fingerprint, &unfiltered_envs).expect("validation succeeds");

        assert!(changes.is_empty());
    }

    #[test]
    fn validate_ignores_non_utf8_tracked_env_glob_names() {
        let mut tracked_env_queries = BTreeMap::new();
        tracked_env_queries.insert(TrackedEnvQuery::Glob(Str::from("PROBE_*")), BTreeMap::new());
        let fingerprint =
            PostRunFingerprint { tracked_env_queries, ..PostRunFingerprint::default() };

        let mut unfiltered_envs = FxHashMap::default();
        unfiltered_envs.insert(
            EnvName::new(Arc::<OsStr>::from(non_utf8_os_string())),
            Arc::<OsStr>::from(OsStr::new("value")),
        );

        let changes = env_changes(&fingerprint, &unfiltered_envs).expect("validation succeeds");

        assert!(changes.is_empty());
    }

    #[test]
    fn validate_looks_up_tracked_env_names_by_platform_rules() {
        let mut tracked_envs = BTreeMap::new();
        tracked_envs.insert(Str::from("PROBE_ENV"), Some(EnvValueHash::new("value")));
        let fingerprint = PostRunFingerprint { tracked_envs, ..PostRunFingerprint::default() };

        let mut unfiltered_envs = FxHashMap::default();
        unfiltered_envs.insert(
            EnvName::new(Arc::<OsStr>::from(OsStr::new("probe_env"))),
            Arc::<OsStr>::from(OsStr::new("value")),
        );

        let changes = env_changes(&fingerprint, &unfiltered_envs).expect("validation succeeds");

        assert_eq!(changes.is_empty(), cfg!(windows));
    }

    #[test]
    fn validate_matches_tracked_env_prefix_by_platform_rules() {
        let mut tracked_env_queries = BTreeMap::new();
        let mut stored_matches = BTreeMap::new();
        stored_matches.insert(Str::from("probe_a"), EnvValueHash::new("value"));
        tracked_env_queries.insert(TrackedEnvQuery::Prefix(Str::from("PROBE_")), stored_matches);
        let fingerprint =
            PostRunFingerprint { tracked_env_queries, ..PostRunFingerprint::default() };

        let mut unfiltered_envs = FxHashMap::default();
        unfiltered_envs.insert(
            EnvName::new(Arc::<OsStr>::from(OsStr::new("probe_a"))),
            Arc::<OsStr>::from(OsStr::new("value")),
        );

        let changes = env_changes(&fingerprint, &unfiltered_envs).expect("validation succeeds");

        assert_eq!(changes.is_empty(), cfg!(windows));
    }

    /// The check of an input takes its fingerprint from the paths the
    /// lookup read already, and adds the ones it reads: one lookup hashes a
    /// file once. A change after that shows in the next lookup.
    #[test]
    fn input_changes_hash_a_path_once_for_each_lookup() {
        let tmp = tempfile::TempDir::new().unwrap();
        let workspace_root = AbsolutePathBuf::new(tmp.path().to_path_buf()).unwrap();
        let path = RelativePathBuf::new("dep.txt").unwrap();
        let full_path = workspace_root.join(&path);
        std::fs::write(full_path.as_path(), "v1").unwrap();
        let path_reads = HashMap::from([(path.clone(), PathRead { read_dir_entries: false })]);
        let fingerprint = PostRunFingerprint::create(
            &path_reads,
            &Rebuildable::default(),
            &PathGlobSet::default(),
            &FxHashSet::default(),
            &workspace_root,
            None,
            &BTreeMap::new(),
            BTreeMap::new(),
            BTreeMap::new(),
        )
        .unwrap();
        let changes = |seen: &SeenPaths| {
            fingerprint
                .input_changes(
                    &workspace_root,
                    &PathGlobSet::default(),
                    None,
                    FileCheck::First,
                    seen,
                )
                .len()
        };

        // The lookup's selector named the path, so the table holds it.
        let lookup = SeenPaths::default();
        let read = PathRead { read_dir_entries: false };
        let seen = lookup.fingerprint(&workspace_root, &path, read).unwrap();
        assert_eq!(seen, fingerprint.inferred_inputs[&path].fingerprint);
        std::fs::write(full_path.as_path(), "v2").unwrap();
        assert_eq!(changes(&lookup), 0);

        // A lookup that didn't read the path has the check read it, once.
        let next = SeenPaths::default();
        assert_eq!(changes(&next), 1);
        std::fs::write(full_path.as_path(), "v1").unwrap();
        assert_eq!(changes(&next), 1);
        assert_eq!(changes(&SeenPaths::default()), 0);
    }

    #[test]
    fn validate_allows_a_written_input_to_be_missing_but_not_changed() {
        let tmp = tempfile::TempDir::new().unwrap();
        let workspace_root = AbsolutePathBuf::new(tmp.path().to_path_buf()).unwrap();
        let path = RelativePathBuf::new("state.txt").unwrap();
        let full_path = workspace_root.join(&path);
        std::fs::write(full_path.as_path(), "v1").unwrap();

        let path_reads = HashMap::from([(path.clone(), PathRead { read_dir_entries: false })]);
        let create = |written| {
            PostRunFingerprint::create(
                &path_reads,
                &Rebuildable::new(
                    written,
                    FxHashSet::default(),
                    FxHashSet::default(),
                    &workspace_root,
                    None,
                ),
                &PathGlobSet::default(),
                &FxHashSet::default(),
                &workspace_root,
                None,
                &BTreeMap::new(),
                BTreeMap::new(),
                BTreeMap::new(),
            )
            .unwrap()
        };
        let written = create(FxHashSet::from_iter([path]));
        let read_only = create(FxHashSet::default());
        let validate = |fingerprint: &PostRunFingerprint| {
            fingerprint
                .input_changes(
                    &workspace_root,
                    &PathGlobSet::default(),
                    None,
                    FileCheck::First,
                    &SeenPaths::default(),
                )
                .pop()
                .map(Result::unwrap)
        };

        std::fs::remove_file(full_path.as_path()).unwrap();
        assert!(validate(&written).is_none());
        assert!(matches!(
            validate(&read_only),
            Some(Change::File { kind: InputChangeKind::Removed, .. })
        ));

        std::fs::write(full_path.as_path(), "garbage").unwrap();
        assert!(matches!(
            validate(&written),
            Some(Change::File { kind: InputChangeKind::ContentModified, .. })
        ));
    }

    #[test]
    fn create_skips_folders_holding_only_written_files() {
        let tmp = tempfile::TempDir::new().unwrap();
        let workspace_root = AbsolutePathBuf::new(tmp.path().to_path_buf()).unwrap();
        let rel = |path: &str| RelativePathBuf::new(path).unwrap();
        for dir in ["out/sub", "mixed", "holds_empty/empty"] {
            std::fs::create_dir_all(workspace_root.join(dir).as_path()).unwrap();
        }
        let written = ["out/a.txt", "out/sub/b.txt", "mixed/a.txt", "holds_empty/a.txt"];
        for file in written.iter().copied().chain(["out/.DS_Store", "mixed/notes.txt"]) {
            std::fs::write(workspace_root.join(file).as_path(), "x").unwrap();
        }

        let path_reads = ["out", "out/sub", "mixed", "holds_empty"]
            .into_iter()
            .map(|dir| (rel(dir), PathRead { read_dir_entries: true }))
            .collect();
        let fingerprint = PostRunFingerprint::create(
            &path_reads,
            &Rebuildable::new(
                written.into_iter().map(rel).collect(),
                FxHashSet::default(),
                FxHashSet::default(),
                &workspace_root,
                None,
            )
            .with_folders(&workspace_root, None),
            &PathGlobSet::default(),
            &FxHashSet::default(),
            &workspace_root,
            None,
            &BTreeMap::new(),
            BTreeMap::new(),
            BTreeMap::new(),
        )
        .unwrap();

        let mut fingerprinted: Vec<&str> =
            fingerprint.inferred_inputs.keys().map(|path| path.as_str()).collect();
        fingerprinted.sort_unstable();
        assert_eq!(fingerprinted, ["holds_empty", "mixed"]);
    }

    #[test]
    fn folders_gone_after_the_run_play_no_part() {
        let tmp = tempfile::TempDir::new().unwrap();
        let workspace_root = AbsolutePathBuf::new(tmp.path().to_path_buf()).unwrap();
        let rel = |path: &str| RelativePathBuf::new(path).unwrap();
        std::fs::create_dir(workspace_root.join("out").as_path()).unwrap();
        std::fs::write(workspace_root.join("out/a.txt").as_path(), "x").unwrap();

        // `out/tmp` and the file the task wrote in it are gone after the run,
        // like Astro's `dist/.prerender`.
        let rebuildable = Rebuildable::new(
            ["out/a.txt", "out/tmp/b.txt"].into_iter().map(rel).collect(),
            FxHashSet::default(),
            FxHashSet::default(),
            &workspace_root,
            None,
        )
        .with_folders(&workspace_root, None);
        assert!(rebuildable.is_rebuildable_folder(&rel("out")));
        assert!(!rebuildable.is_rebuildable_folder(&rel("out/tmp")));
    }

    #[test]
    fn empty_folders_the_task_made_are_rebuildable() {
        let tmp = tempfile::TempDir::new().unwrap();
        let workspace_root = AbsolutePathBuf::new(tmp.path().to_path_buf()).unwrap();
        let rel = |path: &str| RelativePathBuf::new(path).unwrap();
        for dir in ["out/empty", "out/drained", "mixed/made"] {
            std::fs::create_dir_all(workspace_root.join(dir).as_path()).unwrap();
        }
        for file in ["out/a.txt", "out/empty/.DS_Store", "mixed/made/notes.txt"] {
            std::fs::write(workspace_root.join(file).as_path(), "x").unwrap();
        }

        // `out/tmp` and the file the task wrote in it are gone after the run,
        // and so is the file it wrote in `out/drained`.
        let new = || {
            Rebuildable::new(
                ["out/a.txt", "out/tmp/b.txt", "out/drained/c.txt"].into_iter().map(rel).collect(),
                FxHashSet::default(),
                ["out", "out/empty", "out/tmp", "out/drained", "mixed/made"]
                    .into_iter()
                    .map(rel)
                    .collect(),
                &workspace_root,
                None,
            )
        };
        let empty_folders = FxHashSet::from_iter([rel("out/empty"), rel("out/drained")]);
        let rebuildable = new().with_folders(&workspace_root, None);
        assert_eq!(rebuildable.empty_folders(), &empty_folders);
        // Without climbing, the archive gets the same empty folders.
        assert_eq!(new().with_empty_folders(&workspace_root, None).empty_folders(), &empty_folders);

        let path_reads = ["out", "out/empty", "mixed", "mixed/made"]
            .into_iter()
            .map(|dir| (rel(dir), PathRead { read_dir_entries: false }))
            .collect();
        let fingerprint = PostRunFingerprint::create(
            &path_reads,
            &rebuildable,
            &PathGlobSet::default(),
            &FxHashSet::default(),
            &workspace_root,
            None,
            &BTreeMap::new(),
            BTreeMap::new(),
            BTreeMap::new(),
        )
        .unwrap();
        let mut fingerprinted: Vec<&str> =
            fingerprint.inferred_inputs.keys().map(|path| path.as_str()).collect();
        fingerprinted.sort_unstable();
        assert_eq!(fingerprinted, ["mixed", "mixed/made"]);
    }

    #[test]
    fn files_under_a_renamed_folder_count_as_written() {
        let tmp = tempfile::TempDir::new().unwrap();
        let workspace_root = AbsolutePathBuf::new(tmp.path().to_path_buf()).unwrap();
        let rel = |path: &str| RelativePathBuf::new(path).unwrap();
        std::fs::create_dir_all(workspace_root.join("deps/sub").as_path()).unwrap();
        for file in ["deps/a.js", "deps/sub/b.js", "deps/.DS_Store"] {
            std::fs::write(workspace_root.join(file).as_path(), "x").unwrap();
        }

        // `deps` was renamed into place, so only the folder was recorded. Its
        // `.DS_Store` doesn't count.
        let rebuildable = Rebuildable::new(
            FxHashSet::default(),
            FxHashSet::from_iter([rel("deps")]),
            FxHashSet::default(),
            &workspace_root,
            None,
        )
        .with_folders(&workspace_root, None);
        let mut written: Vec<&str> =
            rebuildable.written().iter().map(|path| path.as_str()).collect();
        written.sort_unstable();
        assert_eq!(written, ["deps/a.js", "deps/sub/b.js"]);

        let path_reads = HashMap::from([
            (rel("deps"), PathRead { read_dir_entries: true }),
            (rel("deps/a.js"), PathRead { read_dir_entries: false }),
        ]);
        let fingerprint = PostRunFingerprint::create(
            &path_reads,
            &rebuildable,
            &PathGlobSet::default(),
            &FxHashSet::default(),
            &workspace_root,
            None,
            &BTreeMap::new(),
            BTreeMap::new(),
            BTreeMap::new(),
        )
        .unwrap();
        let fingerprinted: Vec<&str> =
            fingerprint.inferred_inputs.keys().map(|path| path.as_str()).collect();
        assert_eq!(fingerprinted, ["deps/a.js"]);
        assert!(fingerprint.inferred_inputs[&rel("deps/a.js")].may_be_missing);
    }

    #[test]
    fn a_gone_folder_the_task_wrote_in_counts_as_written() {
        let tmp = tempfile::TempDir::new().unwrap();
        let workspace_root = AbsolutePathBuf::new(tmp.path().to_path_buf()).unwrap();
        let rel = |path: &str| RelativePathBuf::new(path).unwrap();
        // Vite's dependency optimizer probes a fresh folder name, makes the
        // folder, writes in it, and renames it into place. fspy records the
        // probe as a read, the folder as made, the file as a write, and
        // `.vite/deps` as the rename target, but nothing for the rename's
        // source.
        let full_path = |path: &str| workspace_root.join(rel(path));
        std::fs::create_dir_all(full_path(".vite/deps_temp_1a2b").as_path()).unwrap();
        std::fs::write(full_path(".vite/deps_temp_1a2b/package.json").as_path(), "{}").unwrap();
        std::fs::write(full_path(".vite/notes.txt").as_path(), "").unwrap();
        std::fs::rename(
            full_path(".vite/deps_temp_1a2b").as_path(),
            full_path(".vite/deps").as_path(),
        )
        .unwrap();

        let path_reads = [".vite", ".vite/deps_temp_1a2b", ".vite/probe"]
            .map(|read| (rel(read), PathRead { read_dir_entries: false }));
        let fingerprint = PostRunFingerprint::create(
            &HashMap::from(path_reads),
            &Rebuildable::new(
                FxHashSet::from_iter([rel(".vite/deps_temp_1a2b/package.json")]),
                FxHashSet::from_iter([rel(".vite/deps")]),
                FxHashSet::from_iter([rel(".vite/deps_temp_1a2b")]),
                &workspace_root,
                None,
            )
            .with_folders(&workspace_root, None),
            &PathGlobSet::default(),
            &FxHashSet::default(),
            &workspace_root,
            None,
            &BTreeMap::new(),
            BTreeMap::new(),
            BTreeMap::new(),
        )
        .unwrap();

        let may_be_missing = |read: &str| fingerprint.inferred_inputs[&rel(read)].may_be_missing;
        assert!(may_be_missing(".vite/deps_temp_1a2b"));
        // A folder that is still there with other files, or a path the task
        // only probed, isn't.
        assert!(!may_be_missing(".vite"));
        assert!(!may_be_missing(".vite/probe"));
    }

    #[test]
    fn a_write_record_on_a_folder_is_ignored() {
        let tmp = tempfile::TempDir::new().unwrap();
        let workspace_root = AbsolutePathBuf::new(tmp.path().to_path_buf()).unwrap();
        let rel = |path: &str| RelativePathBuf::new(path).unwrap();
        std::fs::create_dir_all(workspace_root.join("deps").as_path()).unwrap();
        std::fs::write(workspace_root.join("deps/a.js").as_path(), "x").unwrap();

        // An open of `deps` with write access puts nothing under it, and a read
        // of it must still find it.
        let rebuildable = Rebuildable::new(
            FxHashSet::from_iter([rel("deps")]),
            FxHashSet::default(),
            FxHashSet::default(),
            &workspace_root,
            None,
        )
        .with_folders(&workspace_root, None);
        let file = PathFingerprint::FileContentHash(0);
        assert!(!rebuildable.may_be_missing(&rel("deps/a.js"), &file, &workspace_root));
        assert!(!rebuildable.may_be_missing(
            &rel("deps"),
            &PathFingerprint::Folder(None),
            &workspace_root
        ));
        assert!(!rebuildable.is_rebuildable_folder(&rel("deps")));
        let path_reads = HashMap::from([(rel("deps"), PathRead { read_dir_entries: false })]);
        let fingerprint = PostRunFingerprint::create(
            &path_reads,
            &rebuildable,
            &PathGlobSet::default(),
            &FxHashSet::default(),
            &workspace_root,
            None,
            &BTreeMap::new(),
            BTreeMap::new(),
            BTreeMap::new(),
        )
        .unwrap();
        assert!(!fingerprint.inferred_inputs[&rel("deps")].may_be_missing);
    }

    #[test]
    fn listings_leave_out_entries_the_task_can_rebuild() {
        let tmp = tempfile::TempDir::new().unwrap();
        let workspace_root = AbsolutePathBuf::new(tmp.path().to_path_buf()).unwrap();
        let rel = |path: &str| RelativePathBuf::new(path).unwrap();
        for dir in ["pkg/gen", "pkg/mixed"] {
            std::fs::create_dir_all(workspace_root.join(dir).as_path()).unwrap();
        }
        let written = ["pkg/gen/a.txt", "pkg/out.txt", "pkg/mixed/a.txt"];
        for file in written.iter().copied().chain(["pkg/mixed/notes.txt"]) {
            std::fs::write(workspace_root.join(file).as_path(), "x").unwrap();
        }

        let path_reads = HashMap::from([(rel("pkg"), PathRead { read_dir_entries: true })]);
        let fingerprint = PostRunFingerprint::create(
            &path_reads,
            &Rebuildable::new(
                written.into_iter().map(rel).collect(),
                FxHashSet::default(),
                FxHashSet::default(),
                &workspace_root,
                None,
            )
            .with_folders(&workspace_root, None),
            &PathGlobSet::default(),
            &FxHashSet::default(),
            &workspace_root,
            None,
            &BTreeMap::new(),
            BTreeMap::new(),
            BTreeMap::new(),
        )
        .unwrap();
        assert_eq!(
            fingerprint.inferred_inputs[&rel("pkg")].fingerprint,
            PathFingerprint::Folder(Some(DirListing {
                entries: BTreeMap::from([("mixed".into(), DirEntryKind::Dir)]),
                ignored_entries: BTreeSet::from(["gen".into(), "out.txt".into()]),
            }))
        );

        let validate = || {
            fingerprint
                .input_changes(
                    &workspace_root,
                    &PathGlobSet::default(),
                    None,
                    FileCheck::First,
                    &SeenPaths::default(),
                )
                .pop()
                .map(Result::unwrap)
        };
        assert!(validate().is_none());
        std::fs::remove_dir_all(workspace_root.join("pkg/gen").as_path()).unwrap();
        std::fs::remove_file(workspace_root.join("pkg/out.txt").as_path()).unwrap();
        assert!(validate().is_none());

        std::fs::write(workspace_root.join("pkg/notes.txt").as_path(), "x").unwrap();
        match validate() {
            Some(Change::File { kind: InputChangeKind::Added, path }) => {
                assert_eq!(path.as_str(), "pkg/notes.txt");
            }
            other => panic!("expected `pkg/notes.txt` added, got {other:?}"),
        }
    }

    #[test]
    fn listings_leave_out_entries_the_input_config_excludes() {
        let tmp = tempfile::TempDir::new().unwrap();
        let workspace_root = AbsolutePathBuf::new(tmp.path().to_path_buf()).unwrap();
        let rel = |path: &str| RelativePathBuf::new(path).unwrap();
        for dir in ["pkg/gen", "pkg/src"] {
            std::fs::create_dir_all(workspace_root.join(dir).as_path()).unwrap();
        }
        std::fs::write(workspace_root.join("pkg/tool.log").as_path(), "x").unwrap();

        // `pkg/out/**` matches `pkg/out` itself, `pkg/gen/*` only what is in
        // `pkg/gen`. The tool reported `pkg/tool.log`, which is there, and
        // `pkg/.cache`, which isn't, as ignored inputs.
        let input_negative_globs = PathGlobSet::new(&["pkg/out/**", "pkg/gen/*"]).unwrap();
        let ignored_inputs =
            FxHashSet::from_iter([rel("pkg/tool.log"), rel("pkg/.cache"), rel("other/x")]);
        let path_reads = HashMap::from([(rel("pkg"), PathRead { read_dir_entries: true })]);
        let fingerprint = PostRunFingerprint::create(
            &path_reads,
            &Rebuildable::default(),
            &input_negative_globs,
            &ignored_inputs,
            &workspace_root,
            None,
            &BTreeMap::new(),
            BTreeMap::new(),
            BTreeMap::new(),
        )
        .unwrap();
        assert_eq!(
            fingerprint.inferred_inputs[&rel("pkg")].fingerprint,
            PathFingerprint::Folder(Some(DirListing {
                entries: BTreeMap::from([
                    ("gen".into(), DirEntryKind::Dir),
                    ("src".into(), DirEntryKind::Dir),
                ]),
                ignored_entries: BTreeSet::from([".cache".into(), "tool.log".into()]),
            }))
        );

        let validate = || {
            fingerprint
                .input_changes(
                    &workspace_root,
                    &input_negative_globs,
                    None,
                    FileCheck::First,
                    &SeenPaths::default(),
                )
                .pop()
                .map(Result::unwrap)
        };
        std::fs::create_dir(workspace_root.join("pkg/out").as_path()).unwrap();
        std::fs::create_dir(workspace_root.join("pkg/.cache").as_path()).unwrap();
        std::fs::remove_file(workspace_root.join("pkg/tool.log").as_path()).unwrap();
        assert!(validate().is_none());

        std::fs::write(workspace_root.join("pkg/notes.txt").as_path(), "x").unwrap();
        match validate() {
            Some(Change::File { kind: InputChangeKind::Added, path }) => {
                assert_eq!(path.as_str(), "pkg/notes.txt");
            }
            other => panic!("expected `pkg/notes.txt` added, got {other:?}"),
        }
    }

    #[test]
    fn listings_leave_out_built_in_ignored_entries() {
        let tmp = tempfile::TempDir::new().unwrap();
        let workspace_root = AbsolutePathBuf::new(tmp.path().to_path_buf()).unwrap();
        let rel = |path: &str| RelativePathBuf::new(path).unwrap();
        for dir in [
            ".git",
            "node_modules/.vite/task-cache",
            "node_modules/.vite-temp",
            "node_modules/pkg",
            "packages/app/node_modules/dep",
        ] {
            std::fs::create_dir_all(workspace_root.join(dir).as_path()).unwrap();
        }
        std::fs::write(
            workspace_root.join("node_modules/.pnpm-workspace-state-v1.json").as_path(),
            "{}",
        )
        .unwrap();

        let cache_root = rel("node_modules/.vite/task-cache");
        let path_reads = HashMap::from([
            (rel(""), PathRead { read_dir_entries: true }),
            (rel("node_modules"), PathRead { read_dir_entries: true }),
            (rel("node_modules/.vite"), PathRead { read_dir_entries: true }),
            (rel("packages/app/node_modules"), PathRead { read_dir_entries: true }),
        ]);
        let fingerprint = PostRunFingerprint::create(
            &path_reads,
            &Rebuildable::default(),
            &PathGlobSet::default(),
            &FxHashSet::default(),
            &workspace_root,
            Some(&cache_root),
            &BTreeMap::new(),
            BTreeMap::new(),
            BTreeMap::new(),
        )
        .unwrap();

        let entries_of = |dir: &str| match &fingerprint.inferred_inputs[&rel(dir)].fingerprint {
            PathFingerprint::Folder(Some(listing)) => {
                listing.entries.keys().map(Str::as_str).collect::<Vec<_>>()
            }
            other => panic!("expected folder listing for `{dir}`, got {other:?}"),
        };
        assert_eq!(entries_of(""), ["node_modules", "packages"]);
        assert_eq!(entries_of("node_modules"), [".vite", "pkg"]);
        assert!(entries_of("node_modules/.vite").is_empty());
        assert_eq!(entries_of("packages/app/node_modules"), ["dep"]);

        let validate = || {
            fingerprint
                .input_changes(
                    &workspace_root,
                    &PathGlobSet::default(),
                    Some(&cache_root),
                    FileCheck::First,
                    &SeenPaths::default(),
                )
                .pop()
                .map(Result::unwrap)
        };

        // Removing existing ignored entries and adding new ones still hits.
        std::fs::remove_dir(workspace_root.join(".git").as_path()).unwrap();
        std::fs::write(workspace_root.join(".git").as_path(), "gitdir: ../main/.git").unwrap();
        std::fs::remove_file(
            workspace_root.join("node_modules/.pnpm-workspace-state-v1.json").as_path(),
        )
        .unwrap();
        std::fs::remove_dir(workspace_root.join("node_modules/.vite-temp").as_path()).unwrap();
        std::fs::remove_dir(workspace_root.join("node_modules/.vite/task-cache").as_path())
            .unwrap();
        std::fs::write(
            workspace_root
                .join("packages/app/node_modules/.pnpm-workspace-state-v2.json")
                .as_path(),
            "{}",
        )
        .unwrap();
        std::fs::create_dir(workspace_root.join("packages/app/node_modules/.vite-temp").as_path())
            .unwrap();
        assert!(validate().is_none());

        // A real entry added to a listed `node_modules` folder still misses.
        std::fs::create_dir(workspace_root.join("packages/app/node_modules/extra").as_path())
            .unwrap();
        match validate() {
            Some(Change::File { kind: InputChangeKind::Added, path }) => {
                assert_eq!(path.as_str(), "packages/app/node_modules/extra");
            }
            other => panic!("expected `packages/app/node_modules/extra` added, got {other:?}"),
        }
    }

    #[test]
    fn rebuildable_skips_built_in_ignored_entries() {
        let tmp = tempfile::TempDir::new().unwrap();
        let workspace_root = AbsolutePathBuf::new(tmp.path().to_path_buf()).unwrap();
        let rel = |path: &str| RelativePathBuf::new(path).unwrap();
        let cache_root = rel("node_modules/.vite/task-cache");

        // `node_modules` holds a task-written file under `.vite/deps`, plus
        // built-in ignored entries (`.vite-temp`, `.pnpm-workspace-state-*`,
        // and the task cache). Those ignored entries don't block rebuildability.
        for dir in [
            "node_modules/.vite/deps",
            "node_modules/.vite/task-cache/v24",
            "node_modules/.vite-temp",
            "renamed/node_modules/.vite-temp",
        ] {
            std::fs::create_dir_all(workspace_root.join(dir).as_path()).unwrap();
        }
        for file in [
            "node_modules/.vite/deps/a.js",
            "node_modules/.vite/task-cache/v24/cache.db",
            "node_modules/.pnpm-workspace-state-v1.json",
            "renamed/node_modules/out.js",
            "renamed/node_modules/.pnpm-workspace-state-v1.json",
            "renamed/node_modules/.vite-temp/config.timestamp.mjs",
        ] {
            std::fs::write(workspace_root.join(file).as_path(), "x").unwrap();
        }

        let rebuildable = Rebuildable::new(
            FxHashSet::from_iter([rel("node_modules/.vite/deps/a.js")]),
            FxHashSet::from_iter([rel("renamed")]),
            FxHashSet::from_iter([rel("node_modules/.vite")]),
            &workspace_root,
            Some(&cache_root),
        )
        .with_folders(&workspace_root, Some(&cache_root));

        assert!(rebuildable.is_rebuildable_folder(&rel("node_modules/.vite/deps")));
        assert!(rebuildable.is_rebuildable_folder(&rel("node_modules/.vite")));
        assert!(rebuildable.is_rebuildable_folder(&rel("node_modules")));

        // Renamed folders don't pull built-in ignored files into the archive.
        let mut written: Vec<&str> =
            rebuildable.written().iter().map(|path| path.as_str()).collect();
        written.sort_unstable();
        assert_eq!(written, ["node_modules/.vite/deps/a.js", "renamed/node_modules/out.js"]);
    }
}
