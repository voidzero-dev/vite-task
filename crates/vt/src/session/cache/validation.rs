//! Cache entry validation and fallback diagnostics, independent of storage.

use std::{collections::BTreeMap, ffi::OsStr, io, sync::Arc};

use rustc_hash::{FxHashMap, FxHashSet};
use vt_casefold::EnvName;
use vt_glob::path::PathGlobSet;
use vt_path::{AbsolutePath, RelativePath, RelativePathBuf};
use vt_plan::cache_metadata::SpawnFingerprint;

use super::{
    CacheEntryKey, CacheEntryValue, Change, Checked, EnvMismatch, EnvSource, FileCheck,
    InputChangeKind,
    state::{InTree, state_changes},
};
use crate::session::execute::{
    fingerprint::{PathFingerprint, PathRead, SeenPaths},
    glob::hash_file_content,
};

impl CacheEntryValue {
    /// Compare the entry with the current execution: explicit inputs, then
    /// inferred inputs, then the files its run left in place and its state
    /// files, and tracked environment values against
    /// `unfiltered_envs`, the execution's `CacheMetadata::unfiltered_envs`.
    /// `input_negative_globs`, compiled from the entry key's input config,
    /// leave entries out of listings. Returns every env change and, with
    /// [`FileCheck::First`], the first changed file found, or otherwise every
    /// changed file. Nothing when the entry is valid. `seen` holds the paths
    /// the lookup read already, so the check doesn't hash them again.
    /// The changes are partial when the file check stopped early or couldn't
    /// check some files.
    ///
    /// # Errors
    ///
    /// Propagates errors from post-run fingerprint validation. Once a file
    /// changed, the entry misses whatever else changed, so an error checking
    /// the other files or the envs only leaves their changes out.
    #[expect(clippy::too_many_arguments, reason = "what one lookup compares a result with")]
    pub(crate) fn validate(
        &self,
        unfiltered_envs: &FxHashMap<EnvName<Arc<OsStr>>, Arc<OsStr>>,
        globbed_inputs: &BTreeMap<RelativePathBuf, u64>,
        input_negative_globs: &PathGlobSet<'_>,
        workspace_root: &AbsolutePath,
        cache_root: Option<&RelativePath>,
        file_check: FileCheck,
        seen: &SeenPaths,
    ) -> anyhow::Result<Checked> {
        // Without `-v`, the first changed file is enough to know it's a miss.
        let limit = if file_check == FileCheck::First { 1 } else { usize::MAX };
        let mut changes = globbed_input_changes(&self.globbed_inputs, globbed_inputs, limit);
        let mut partial = false;
        if changes.is_empty() || file_check != FileCheck::First {
            let input_changes = self.post_run_fingerprint.input_changes(
                workspace_root,
                input_negative_globs,
                cache_root,
                file_check,
                seen,
            );
            partial |= add_checked(&mut changes, input_changes, "inferred inputs")?;
        }
        if changes.is_empty() || file_check != FileCheck::First {
            changes.extend(left_in_place_changes(&self.left_in_place, workspace_root, limit));
        }
        if changes.is_empty() || file_check != FileCheck::First {
            changes.extend(self.state_file_changes(workspace_root, limit, seen));
        }
        let env_changes = self.post_run_fingerprint.env_changes(unfiltered_envs);
        partial |= add_checked(&mut changes, env_changes, "tracked envs")?;
        // Without `-v`, the file check stops at the first changed file.
        partial |= file_check == FileCheck::First
            && changes.iter().any(|change| matches!(change, Change::File { .. }));
        Ok(Checked { changes, partial })
    }

    /// Run the result's checks: what its strong fingerprint leaves out, which
    /// a result found under one must still match.
    ///
    /// - The paths the task wrote and then read, against the workspace. A
    ///   selector leaves them out, because a later run may find them missing.
    /// - The files the result's run left in place, against the workspace:
    ///   each must be there with the content it had. The result's archive
    ///   doesn't hold them, and the result may be incomplete without them
    ///   (see [`CacheEntryValue::left_in_place`]).
    /// - The files that carried state into the result's run, against the
    ///   workspace (see [`CacheEntryValue::state`]): the outputs that a hit
    ///   leaves must go with the state that is there after it.
    /// - The envs the task's tools asked for, against `unfiltered_envs`, the
    ///   execution's `CacheMetadata::unfiltered_envs`. No key covers them:
    ///   their names are known after the run, and a selector that listed
    ///   them would make every task depend on an index.
    ///
    /// Returns what changed, as [`Self::validate`] does. `seen` holds the
    /// paths the lookup read already: the results a lookup checks often name
    /// the same self-written paths, and each is read once.
    ///
    /// # Errors
    ///
    /// Returns an error if a path or an env can't be checked and nothing
    /// else changed.
    pub(crate) fn check(
        &self,
        unfiltered_envs: &FxHashMap<EnvName<Arc<OsStr>>, Arc<OsStr>>,
        input_negative_globs: &PathGlobSet<'_>,
        workspace_root: &AbsolutePath,
        cache_root: Option<&RelativePath>,
        file_check: FileCheck,
        seen: &SeenPaths,
    ) -> anyhow::Result<Checked> {
        let mut changes = Vec::new();
        let input_changes = self.post_run_fingerprint.self_written_changes(
            workspace_root,
            input_negative_globs,
            cache_root,
            file_check,
            seen,
        );
        let mut partial = add_checked(&mut changes, input_changes, "self-written inputs")?;
        let limit = if file_check == FileCheck::First { 1 } else { usize::MAX };
        if changes.is_empty() || file_check != FileCheck::First {
            changes.extend(left_in_place_changes(&self.left_in_place, workspace_root, limit));
        }
        if changes.is_empty() || file_check != FileCheck::First {
            changes.extend(self.state_file_changes(workspace_root, limit, seen));
        }
        let env_changes = self.post_run_fingerprint.env_changes(unfiltered_envs);
        partial |= add_checked(&mut changes, env_changes, "tracked envs")?;
        partial |= file_check == FileCheck::First
            && changes.iter().any(|change| matches!(change, Change::File { .. }));
        Ok(Checked { changes, partial })
    }

    /// The first `limit` of the result's state files that keep a lookup
    /// from taking it, in path order (see [`state_changes`]): a result that
    /// is bound to the tree of its run needs each of them under
    /// `workspace_root` with the content its run left, and any other result
    /// needs each one that its archive lacks either so or missing. `seen`
    /// holds the paths the lookup read already.
    fn state_file_changes(
        &self,
        workspace_root: &AbsolutePath,
        limit: usize,
        seen: &SeenPaths,
    ) -> Vec<Change> {
        let in_tree = |path: &RelativePathBuf| {
            let read = PathRead { read_dir_entries: false };
            match seen.fingerprint(workspace_root, path, read) {
                Ok(PathFingerprint::NotFound) => InTree::Missing,
                Ok(PathFingerprint::FileContentHash(hash)) => InTree::File(hash),
                // A file that can't be read isn't known to be the one the
                // result's run left.
                Ok(PathFingerprint::Folder(_)) | Err(_) => InTree::Other,
            }
        };
        state_changes(&self.state, self.bound, in_tree, limit)
    }
}

/// The first `limit` of the files `left_in_place` that aren't under
/// `workspace_root` with the content hash recorded for them, in path order:
/// removed, or modified. A file that can't be read counts as modified, since
/// nothing shows it is the file the result was stored next to.
fn left_in_place_changes(
    left_in_place: &BTreeMap<RelativePathBuf, u64>,
    workspace_root: &AbsolutePath,
    limit: usize,
) -> Vec<Change> {
    left_in_place
        .iter()
        .filter_map(|(path, recorded)| {
            let kind = match hash_file_content(&workspace_root.join(path.as_str())) {
                Ok(hash) if hash == *recorded => return None,
                Err(err)
                    if matches!(
                        err.kind(),
                        io::ErrorKind::NotFound | io::ErrorKind::NotADirectory
                    ) =>
                {
                    InputChangeKind::Removed
                }
                Ok(_) | Err(_) => InputChangeKind::ContentModified,
            };
            Some(Change::File { kind, path: path.clone() })
        })
        .take(limit)
        .collect()
}

/// Add to `changes` what a later check of `what` found, one result per change
/// or per thing it couldn't check, or fail with its first error. Once a
/// change is known, the entry misses whatever else changed, so an error then
/// only leaves out what that check would have found, and the returned `true`
/// says the list is partial.
fn add_checked(
    changes: &mut Vec<Change>,
    mut checked: Vec<anyhow::Result<Change>>,
    what: &str,
) -> anyhow::Result<bool> {
    // Changes first, so they're known before any error.
    checked.sort_by_key(Result::is_err);
    let mut partial = false;
    for checked in checked {
        match checked {
            Ok(change) => changes.push(change),
            Err(err) if !changes.is_empty() => {
                tracing::debug!(?err, "failed to check the {what} of a changed entry");
                partial = true;
            }
            Err(err) => return Err(err),
        }
    }
    Ok(partial)
}

impl CacheEntryKey {
    /// Every difference between this stored key and `current`: the spawn
    /// fingerprint, then the input and output configuration. Explains a miss
    /// that found the task's previous entry under this key.
    pub(crate) fn changes_to(&self, current: &Self) -> Vec<Change> {
        // Destructure to ensure we handle all fields when new ones are added.
        let Self { spawn_fingerprint, input_config, output_config } = self;
        let mut changes = spawn_changes(spawn_fingerprint, &current.spawn_fingerprint);
        if *input_config != current.input_config {
            changes.push(Change::InputConfig);
        }
        if *output_config != current.output_config {
            changes.push(Change::OutputConfig);
        }
        changes
    }
}

/// Every difference between two spawn fingerprints.
fn spawn_changes(old: &SpawnFingerprint, new: &SpawnFingerprint) -> Vec<Change> {
    let mut changes = Vec::new();
    let old_env = old.env_fingerprints();
    let new_env = new.env_fingerprints();
    changes.extend(
        EnvMismatch::diff(&old_env.fingerprinted_envs, &new_env.fingerprinted_envs)
            .map(|mismatch| Change::Env { mismatch, source: EnvSource::Fingerprinted }),
    );

    // Check untracked env config changes
    let old_untracked: FxHashSet<_> = old_env.untracked_env_config.iter().collect();
    let new_untracked: FxHashSet<_> = new_env.untracked_env_config.iter().collect();
    for name in old_untracked.difference(&new_untracked) {
        changes.push(Change::UntrackedEnvRemoved { name: (*name).clone() });
    }
    for name in new_untracked.difference(&old_untracked) {
        changes.push(Change::UntrackedEnvAdded { name: (*name).clone() });
    }

    if old.program_fingerprint_debug() != new.program_fingerprint_debug() {
        changes.push(Change::Program { from: old.program(), to: new.program() });
    }
    if old.args() != new.args() {
        changes.push(Change::Args { from: Arc::clone(old.args()), to: Arc::clone(new.args()) });
    }
    if old.cwd() != new.cwd() {
        changes.push(Change::Cwd { from: old.cwd().clone(), to: new.cwd().clone() });
    }

    changes
}

/// Compare stored and current globbed inputs, returning the first `limit`
/// changed paths, in path order. Both maps are `BTreeMap` so we iterate them
/// in sorted lockstep.
fn globbed_input_changes(
    stored: &BTreeMap<RelativePathBuf, u64>,
    current: &BTreeMap<RelativePathBuf, u64>,
    limit: usize,
) -> Vec<Change> {
    let mut changes = Vec::new();
    let mut stored_iter = stored.iter();
    let mut current_iter = current.iter();
    let mut s = stored_iter.next();
    let mut c = current_iter.next();
    let change = |kind, path: &RelativePathBuf| Change::File { kind, path: path.clone() };

    while changes.len() < limit {
        match (s, c) {
            (None, None) => break,
            (Some((sp, _)), None) => {
                changes.push(change(InputChangeKind::Removed, sp));
                s = stored_iter.next();
            }
            (None, Some((cp, _))) => {
                changes.push(change(InputChangeKind::Added, cp));
                c = current_iter.next();
            }
            (Some((sp, sh)), Some((cp, ch))) => match sp.cmp(cp) {
                std::cmp::Ordering::Equal => {
                    if sh != ch {
                        changes.push(change(InputChangeKind::ContentModified, sp));
                    }
                    s = stored_iter.next();
                    c = current_iter.next();
                }
                std::cmp::Ordering::Less => {
                    changes.push(change(InputChangeKind::Removed, sp));
                    s = stored_iter.next();
                }
                std::cmp::Ordering::Greater => {
                    changes.push(change(InputChangeKind::Added, cp));
                    c = current_iter.next();
                }
            },
        }
    }
    changes
}

#[cfg(test)]
mod tests {
    use std::{ffi::OsString, time::Duration};

    use vt_str::Str;

    use super::{super::owned::Told, *};
    use crate::session::{
        cache::{model::Origin, state::StateFile},
        execute::fingerprint::PostRunFingerprint,
    };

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

    /// A tracked env that can't be compared fails the lookup only when the
    /// entry would otherwise be valid. After a changed file, it's a miss.
    #[test]
    fn env_that_cannot_be_compared_fails_only_a_valid_entry() {
        let path = RelativePathBuf::new("a.txt").unwrap();
        let value = CacheEntryValue {
            post_run_fingerprint: PostRunFingerprint {
                tracked_envs: BTreeMap::from([(Str::from("PROBE_ENV"), None)]),
                ..PostRunFingerprint::default()
            },
            std_outputs: Arc::new([]),
            duration: Duration::ZERO,
            globbed_inputs: BTreeMap::from([(path.clone(), 1)]),
            output_archive: None,
            output_files: Vec::new(),
            left_in_place: BTreeMap::new(),
            told: Told::default(),
            state: BTreeMap::new(),
            bound: false,
            origin: Origin::unknown(),
        };
        let unfiltered_envs = FxHashMap::from_iter([(
            EnvName::new(Arc::<OsStr>::from(OsStr::new("PROBE_ENV"))),
            Arc::<OsStr>::from(non_utf8_os_string()),
        )]);
        let workspace_root = vt_path::current_dir().unwrap();
        let validate = |inputs| {
            value.validate(
                &unfiltered_envs,
                &inputs,
                &PathGlobSet::default(),
                &workspace_root,
                None,
                FileCheck::First,
                &SeenPaths::default(),
            )
        };

        assert!(validate(BTreeMap::from([(path.clone(), 1)])).is_err());
        let checked = validate(BTreeMap::from([(path.clone(), 2)])).unwrap();
        assert_eq!(
            checked.changes,
            [Change::File { kind: InputChangeKind::ContentModified, path }]
        );
        assert!(checked.partial);
    }

    /// A tracked env that can't be compared after another one changed keeps
    /// that change: it's a miss, not a failed lookup.
    #[test]
    fn env_that_cannot_be_compared_keeps_another_envs_change() {
        let value = CacheEntryValue {
            post_run_fingerprint: PostRunFingerprint {
                tracked_envs: BTreeMap::from([
                    (Str::from("CHANGED_ENV"), None),
                    (Str::from("PROBE_ENV"), None),
                ]),
                ..PostRunFingerprint::default()
            },
            std_outputs: Arc::new([]),
            duration: Duration::ZERO,
            globbed_inputs: BTreeMap::new(),
            output_archive: None,
            output_files: Vec::new(),
            left_in_place: BTreeMap::new(),
            told: Told::default(),
            state: BTreeMap::new(),
            bound: false,
            origin: Origin::unknown(),
        };
        let env = |name: &str, value: OsString| {
            (EnvName::new(Arc::<OsStr>::from(OsStr::new(name))), Arc::<OsStr>::from(value))
        };
        let unfiltered_envs = FxHashMap::from_iter([
            env("CHANGED_ENV", OsString::from("set")),
            env("PROBE_ENV", non_utf8_os_string()),
        ]);
        let workspace_root = vt_path::current_dir().unwrap();
        let changes = value
            .validate(
                &unfiltered_envs,
                &BTreeMap::new(),
                &PathGlobSet::default(),
                &workspace_root,
                None,
                FileCheck::First,
                &SeenPaths::default(),
            )
            .unwrap();
        assert_eq!(
            changes.changes,
            [Change::Env {
                mismatch: EnvMismatch::Added { name: Str::from("CHANGED_ENV") },
                source: EnvSource::Tracked,
            }]
        );
        assert!(changes.partial);
    }

    /// A result's strong fingerprint leaves out the envs its tools asked for.
    /// Its checks compare them: a result from a run that got another value
    /// doesn't match, whatever files the input globs matched then.
    #[test]
    fn checks_compare_the_envs_the_tools_asked_for() {
        use vt_plan::cache_metadata::EnvValueHash;

        let value = CacheEntryValue {
            post_run_fingerprint: PostRunFingerprint {
                tracked_envs: BTreeMap::from([(
                    Str::from("PROBE_ENV"),
                    Some(EnvValueHash::new("dev")),
                )]),
                ..PostRunFingerprint::default()
            },
            std_outputs: Arc::new([]),
            duration: Duration::ZERO,
            globbed_inputs: BTreeMap::from([(RelativePathBuf::new("a.txt").unwrap(), 1)]),
            output_archive: None,
            output_files: Vec::new(),
            left_in_place: BTreeMap::new(),
            told: Told::default(),
            state: BTreeMap::new(),
            bound: false,
            origin: Origin::unknown(),
        };
        let workspace_root = vt_path::current_dir().unwrap();
        let check = |current: Option<&str>| {
            let unfiltered_envs: FxHashMap<_, _> = current
                .map(|current| {
                    (
                        EnvName::new(Arc::<OsStr>::from(OsStr::new("PROBE_ENV"))),
                        Arc::<OsStr>::from(OsStr::new(current)),
                    )
                })
                .into_iter()
                .collect();
            value
                .check(
                    &unfiltered_envs,
                    &PathGlobSet::default(),
                    &workspace_root,
                    None,
                    FileCheck::First,
                    &SeenPaths::default(),
                )
                .unwrap()
        };
        let tracked = |mismatch| Change::Env { mismatch, source: EnvSource::Tracked };
        let name = || Str::from("PROBE_ENV");

        assert!(check(Some("dev")).changes.is_empty());
        let changed = check(Some("prod"));
        assert_eq!(changed.changes, [tracked(EnvMismatch::Changed { name: name() })]);
        assert!(!changed.partial);
        assert_eq!(check(None).changes, [tracked(EnvMismatch::Removed { name: name() })]);
    }

    /// A strong fingerprint holds a result for each state of the envs the
    /// task's tools asked for, and a lookup checks them one after another.
    /// They name the same self-written file, which the lookup hashes once.
    #[test]
    fn checks_of_one_lookup_hash_a_self_written_file_once() {
        use vt_plan::cache_metadata::EnvValueHash;

        use crate::session::execute::{
            fingerprint::{InferredInput, PathFingerprint},
            glob::file_hashes,
        };

        let tmp = tempfile::TempDir::new().unwrap();
        let workspace_root = vt_path::AbsolutePathBuf::new(tmp.path().to_path_buf()).unwrap();
        let state = workspace_root.join("state.txt");
        std::fs::write(&state, "value").unwrap();
        let written = InferredInput {
            fingerprint: PathFingerprint::FileContentHash(hash_file_content(&state).unwrap()),
            may_be_missing: true,
        };
        let result = |mode: &str| CacheEntryValue {
            post_run_fingerprint: PostRunFingerprint {
                inferred_inputs: crate::collections::HashMap::from_iter([(
                    RelativePathBuf::new("state.txt").unwrap(),
                    written.clone(),
                )]),
                tracked_envs: BTreeMap::from([(Str::from("MODE"), Some(EnvValueHash::new(mode)))]),
                ..PostRunFingerprint::default()
            },
            std_outputs: Arc::new([]),
            duration: Duration::ZERO,
            globbed_inputs: BTreeMap::new(),
            output_archive: None,
            output_files: Vec::new(),
            left_in_place: BTreeMap::new(),
            told: Told::default(),
            state: BTreeMap::new(),
            bound: false,
            origin: Origin::unknown(),
        };
        let results = ["a", "b", "c", "d"].map(result);
        let envs = FxHashMap::from_iter([(
            EnvName::new(Arc::<OsStr>::from(OsStr::new("MODE"))),
            Arc::<OsStr>::from(OsStr::new("d")),
        )]);
        let globs = PathGlobSet::default();
        // The results that match, of those one lookup checks with `seen`.
        let matching = |seen: &SeenPaths| {
            let check = |result: &CacheEntryValue| {
                result.check(&envs, &globs, &workspace_root, None, FileCheck::All, seen).unwrap()
            };
            results.iter().filter(|result| check(result).changes.is_empty()).count()
        };

        let hashed = file_hashes(&state);
        let lookup = SeenPaths::default();
        assert_eq!(matching(&lookup), 1);
        assert_eq!(file_hashes(&state) - hashed, 1);
        // A change after that shows in the next lookup, which hashes the
        // file once more.
        std::fs::write(&state, "other").unwrap();
        assert_eq!(matching(&lookup), 1);
        assert_eq!(matching(&SeenPaths::default()), 0);
        assert_eq!(file_hashes(&state) - hashed, 2);
    }

    /// A result names the files its run left in place. Its checks pass only
    /// where each is there with the content it had, and a miss names the one
    /// that is gone or changed: the first one without `-v`, every one with
    /// it.
    #[test]
    fn checks_compare_the_files_the_run_left_in_place() {
        let tmp = tempfile::TempDir::new().unwrap();
        let workspace_root = vt_path::AbsolutePathBuf::new(tmp.path().to_path_buf()).unwrap();
        let rel = |path| RelativePathBuf::new(path).unwrap();
        let write = |path: &str, content: &str| {
            let path = workspace_root.join(path);
            std::fs::create_dir_all(path.parent().unwrap()).unwrap();
            std::fs::write(&path, content).unwrap();
        };
        write("dist/a.js", "a");
        write("dist/b.js", "b");
        let hash = |path: &str| hash_file_content(&workspace_root.join(path)).unwrap();
        let value = CacheEntryValue {
            post_run_fingerprint: PostRunFingerprint::default(),
            std_outputs: Arc::new([]),
            duration: Duration::ZERO,
            globbed_inputs: BTreeMap::new(),
            output_archive: None,
            output_files: Vec::new(),
            left_in_place: BTreeMap::from([
                (rel("dist/a.js"), hash("dist/a.js")),
                (rel("dist/b.js"), hash("dist/b.js")),
            ]),
            told: Told::default(),
            state: BTreeMap::new(),
            bound: false,
            origin: Origin::unknown(),
        };
        let envs = FxHashMap::default();
        let globs = PathGlobSet::default();
        let check = |file_check| {
            value
                .check(&envs, &globs, &workspace_root, None, file_check, &SeenPaths::default())
                .unwrap()
        };
        let validate = |file_check| {
            value
                .validate(
                    &envs,
                    &BTreeMap::new(),
                    &globs,
                    &workspace_root,
                    None,
                    file_check,
                    &SeenPaths::default(),
                )
                .unwrap()
        };
        let file = |kind, path| Change::File { kind, path: rel(path) };

        for file_check in [FileCheck::First, FileCheck::All] {
            assert!(check(file_check).changes.is_empty());
            assert!(validate(file_check).changes.is_empty());
        }

        // Another content of the same length, and a file that is gone.
        write("dist/a.js", "A");
        std::fs::remove_file(workspace_root.join("dist/b.js")).unwrap();
        let both = [
            file(InputChangeKind::ContentModified, "dist/a.js"),
            file(InputChangeKind::Removed, "dist/b.js"),
        ];
        let first = check(FileCheck::First);
        assert_eq!(first.changes, both[..1]);
        assert!(first.partial);
        let all = check(FileCheck::All);
        assert_eq!(all.changes, both);
        assert!(!all.partial);
        assert_eq!(validate(FileCheck::First).changes, both[..1]);
        assert_eq!(validate(FileCheck::All).changes, both);

        // A folder at the file's path isn't the file either.
        std::fs::remove_file(workspace_root.join("dist/a.js")).unwrap();
        std::fs::create_dir(workspace_root.join("dist/a.js")).unwrap();
        assert_eq!(check(FileCheck::First).changes, both[..1]);
        // Without its folder, the file is gone.
        std::fs::remove_dir_all(workspace_root.join("dist")).unwrap();
        write("dist", "a file where the folder was");
        assert_eq!(
            check(FileCheck::All).changes,
            [file(InputChangeKind::Removed, "dist/a.js"), both[1].clone()]
        );
    }

    /// A result names the files that carried state into its run. The checks
    /// of a result that is bound to the tree of its run pass only where each
    /// is there with the content the run left. Any other result needs that
    /// of the ones its archive lacks alone, and takes a missing one too: a
    /// hit of it puts the archived ones in place.
    #[test]
    fn checks_compare_the_state_files_of_the_run() {
        let tmp = tempfile::TempDir::new().unwrap();
        let workspace_root = vt_path::AbsolutePathBuf::new(tmp.path().to_path_buf()).unwrap();
        let rel = |path| RelativePathBuf::new(path).unwrap();
        let write =
            |path: &str, content: &str| std::fs::write(workspace_root.join(path), content).unwrap();
        write("kept.info", "kept");
        write("tool.info", "info");
        let hash = |path: &str| Some(hash_file_content(&workspace_root.join(path)).unwrap());
        // `kept.info` stays out of the archive, and `tool.info` is in it
        // when `archived`.
        let result = |bound, archived| CacheEntryValue {
            post_run_fingerprint: PostRunFingerprint::default(),
            std_outputs: Arc::new([]),
            duration: Duration::ZERO,
            globbed_inputs: BTreeMap::new(),
            output_archive: None,
            output_files: Vec::new(),
            left_in_place: BTreeMap::new(),
            told: Told::default(),
            state: BTreeMap::from([
                (rel("kept.info"), StateFile { hash: hash("kept.info"), archived: false }),
                (rel("tool.info"), StateFile { hash: hash("tool.info"), archived }),
            ]),
            bound,
            origin: Origin::unknown(),
        };
        let results = [result(true, true), result(true, false), result(false, true)];
        let [bound, bound_unarchived, whole] = &results;
        let whole_unarchived = result(false, false);
        let envs = FxHashMap::default();
        let globs = PathGlobSet::default();
        let check = |value: &CacheEntryValue, file_check| {
            let seen = SeenPaths::default();
            let checked =
                value.check(&envs, &globs, &workspace_root, None, file_check, &seen).unwrap();
            let validated = value
                .validate(&envs, &BTreeMap::new(), &globs, &workspace_root, None, file_check, &seen)
                .unwrap();
            assert_eq!(checked.changes, validated.changes);
            checked.changes
        };
        let file = |kind, path| Change::File { kind, path: rel(path) };
        let modified = |path| file(InputChangeKind::ContentModified, path);

        for value in [bound, bound_unarchived, whole, &whole_unarchived] {
            assert!(check(value, FileCheck::All).is_empty());
        }

        // Another build left its state in `tool.info`.
        write("tool.info", "INFO");
        assert_eq!(check(bound, FileCheck::All), [modified("tool.info")]);
        assert_eq!(check(bound_unarchived, FileCheck::All), [modified("tool.info")]);
        assert_eq!(check(&whole_unarchived, FileCheck::All), [modified("tool.info")]);
        // A hit of the whole result puts its own `tool.info` in place.
        assert!(check(whole, FileCheck::All).is_empty());

        // Both changed: the first one without `-v`, every one with it.
        write("kept.info", "KEPT");
        let both = [modified("kept.info"), modified("tool.info")];
        assert_eq!(check(bound, FileCheck::First), both[..1]);
        assert_eq!(check(bound, FileCheck::All), both);
        assert_eq!(check(whole, FileCheck::All), both[..1]);

        // A state file that is gone carries nothing into the outputs a hit
        // of a whole result leaves. A bound result has only some of the
        // outputs, so it needs the file.
        std::fs::remove_file(workspace_root.join("kept.info")).unwrap();
        std::fs::remove_file(workspace_root.join("tool.info")).unwrap();
        assert!(check(whole, FileCheck::All).is_empty());
        assert!(check(&whole_unarchived, FileCheck::All).is_empty());
        let removed = |path| file(InputChangeKind::Removed, path);
        assert_eq!(check(bound, FileCheck::All), [removed("kept.info"), removed("tool.info")]);

        // A folder at the path isn't the file, and neither is a file whose
        // content the run couldn't hash.
        std::fs::create_dir(workspace_root.join("kept.info")).unwrap();
        assert_eq!(check(whole, FileCheck::All), both[..1]);
        std::fs::remove_dir(workspace_root.join("kept.info")).unwrap();
        write("kept.info", "kept");
        let mut unhashed = whole_unarchived;
        unhashed.state.insert(rel("kept.info"), StateFile { hash: None, archived: false });
        assert_eq!(check(&unhashed, FileCheck::All), both[..1]);
    }

    /// Without `-v`, the file check stops at the first changed explicit
    /// input; with it, every one is listed in path order.
    #[test]
    fn every_changed_explicit_input_is_listed_when_checking_all() {
        let rel = |path| RelativePathBuf::new(path).unwrap();
        let value = CacheEntryValue {
            post_run_fingerprint: PostRunFingerprint::default(),
            std_outputs: Arc::new([]),
            duration: Duration::ZERO,
            globbed_inputs: BTreeMap::from([(rel("a.txt"), 1), (rel("b.txt"), 1)]),
            output_archive: None,
            output_files: Vec::new(),
            left_in_place: BTreeMap::new(),
            told: Told::default(),
            state: BTreeMap::new(),
            bound: false,
            origin: Origin::unknown(),
        };
        let current = BTreeMap::from([(rel("a.txt"), 2), (rel("c.txt"), 1)]);
        let workspace_root = vt_path::current_dir().unwrap();
        let validate = |file_check| {
            value
                .validate(
                    &FxHashMap::default(),
                    &current,
                    &PathGlobSet::default(),
                    &workspace_root,
                    None,
                    file_check,
                    &SeenPaths::default(),
                )
                .unwrap()
        };
        let file = |kind, path| Change::File { kind, path: rel(path) };

        let first = validate(FileCheck::First);
        assert_eq!(first.changes, [file(InputChangeKind::ContentModified, "a.txt")]);
        assert!(first.partial);
        let all = validate(FileCheck::All);
        assert_eq!(
            all.changes,
            [
                file(InputChangeKind::ContentModified, "a.txt"),
                file(InputChangeKind::Removed, "b.txt"),
                file(InputChangeKind::Added, "c.txt"),
            ]
        );
        assert!(!all.partial);
    }

    /// With `-v`, a listed folder that gains a valid entry and one whose name
    /// isn't a valid path keeps the valid one: it's a miss, not a failed
    /// lookup. Only Unix allows a `\` in a file name, so only Unix can test it.
    #[cfg(unix)]
    #[test]
    fn folder_entry_that_cannot_be_named_keeps_the_others() {
        use crate::session::execute::fingerprint::{DirListing, InferredInput, PathFingerprint};

        let tmp = tempfile::TempDir::new().unwrap();
        let workspace_root = vt_path::AbsolutePathBuf::new(tmp.path().to_path_buf()).unwrap();
        std::fs::create_dir(workspace_root.join("dir").as_path()).unwrap();
        std::fs::write(workspace_root.join("dir/a.txt").as_path(), "x").unwrap();
        std::fs::write(workspace_root.join("dir/a\\b").as_path(), "x").unwrap();
        let rel = |path| RelativePathBuf::new(path).unwrap();
        let listing = DirListing {
            entries: BTreeMap::new(),
            ignored_entries: std::collections::BTreeSet::new(),
        };
        let value = CacheEntryValue {
            post_run_fingerprint: PostRunFingerprint {
                inferred_inputs: crate::collections::HashMap::from_iter([(
                    rel("dir"),
                    InferredInput {
                        fingerprint: PathFingerprint::Folder(Some(listing)),
                        may_be_missing: false,
                    },
                )]),
                ..PostRunFingerprint::default()
            },
            std_outputs: Arc::new([]),
            duration: Duration::ZERO,
            globbed_inputs: BTreeMap::new(),
            output_archive: None,
            output_files: Vec::new(),
            left_in_place: BTreeMap::new(),
            told: Told::default(),
            state: BTreeMap::new(),
            bound: false,
            origin: Origin::unknown(),
        };
        let validate = |file_check| {
            value.validate(
                &FxHashMap::default(),
                &BTreeMap::new(),
                &PathGlobSet::default(),
                &workspace_root,
                None,
                file_check,
                &SeenPaths::default(),
            )
        };

        let checked = validate(FileCheck::All).unwrap();
        assert_eq!(
            checked.changes,
            [Change::File { kind: InputChangeKind::Added, path: rel("dir/a.txt") }]
        );
        assert!(checked.partial);
    }
}
