//! Cache entry validation and fallback diagnostics, independent of storage.

use std::{collections::BTreeMap, ffi::OsStr, sync::Arc};

use rustc_hash::{FxHashMap, FxHashSet};
use vt_casefold::EnvName;
use vt_glob::path::PathGlobSet;
use vt_path::{AbsolutePath, AbsolutePathBuf, RelativePathBuf};
use vt_plan::cache_metadata::SpawnFingerprint;
use vt_str::Str;

use super::{
    BaselineDetails, BaselineOutputs, BaselinePath, CacheEntryValue, CacheHit, CacheHitSource,
    CacheMiss, Change, Comparison, EnvMismatch, EnvSource, ExecutionConfig, FileCheck,
    InputChangeKind, list_outputs,
};
use crate::session::execute::{
    fingerprint::PathFingerprint, fingerprint_reader::FingerprintReader,
};

/// What a lookup validates entries against: the execution's current envs and
/// explicit inputs, and the files under the workspace root. It owns all of
/// them, so that entries can be checked off the scheduler's thread.
#[derive(Clone)]
pub(super) struct Validation {
    pub reader: Arc<FingerprintReader>,
    /// The execution's `CacheMetadata::unfiltered_envs`.
    pub unfiltered_envs: Arc<FxHashMap<EnvName<Arc<OsStr>>, Arc<OsStr>>>,
    pub globbed_inputs: Arc<BTreeMap<RelativePathBuf, u64>>,
    /// Leave paths out of listings, as the input config says.
    pub input_negative_globs: Arc<PathGlobSet<'static>>,
    pub workspace_root: Arc<AbsolutePath>,
    /// Workspace-relative task cache root, left out of directory listings.
    pub cache_root: Option<RelativePathBuf>,
    /// How many changed files to look for.
    pub file_check: FileCheck,
    /// The local cache's folder, which holds its output archives.
    pub dir: AbsolutePathBuf,
}

impl Validation {
    /// Check the entry `value`, run with `config`, in the cache `source`: a
    /// hit if it's valid, whose archive [`CacheHit::open_archive`] still has to
    /// open, or a miss
    /// with what changed. It reads the entry's inputs, so lookups call it off
    /// the scheduler's thread.
    pub(super) fn check(
        &self,
        config: &ExecutionConfig,
        value: CacheEntryValue,
        source: CacheHitSource,
    ) -> Result<CacheHit, CacheMiss> {
        let changes = self.validate(&value);
        let baseline = self.describe(config, &value, source);
        if changes.is_empty() {
            return Ok(CacheHit { value, archive: None, source, baseline });
        }
        // Without `-v`, the file check stops at the first changed file.
        let partial = self.file_check == FileCheck::First
            && changes.iter().any(|change| matches!(change, Change::File { .. }));
        let comparison = Comparison::new(changes, Some(value.duration), partial);
        Err(CacheMiss::Changed(comparison.with_baseline(baseline)))
    }

    /// Compare the entry `value` with the current execution: explicit inputs,
    /// then inferred inputs, and tracked env values. Returns every env change
    /// and, with [`FileCheck::First`], the first changed file found, or
    /// otherwise every changed file. Nothing when the entry is valid. What
    /// can't be read isn't what was recorded, so it's a change, not an error.
    fn validate(&self, value: &CacheEntryValue) -> Vec<Change> {
        // Without `-v`, the first changed file is enough to know it's a miss.
        let limit = if self.file_check == FileCheck::First { 1 } else { usize::MAX };
        let mut changes = globbed_input_changes(&value.globbed_inputs, &self.globbed_inputs, limit);
        if changes.is_empty() || self.file_check != FileCheck::First {
            changes.extend(value.post_run_fingerprint.input_changes(
                &self.reader,
                &self.workspace_root,
                &self.input_negative_globs,
                self.cache_root.as_deref(),
                self.file_check,
            ));
        }
        changes.extend(value.post_run_fingerprint.env_changes(&self.unfiltered_envs));
        changes
    }

    /// With [`FileCheck::AllAndBaseline`], what `vp run -vv` shows of the
    /// cached run `value`, run with `config`, in the cache `source`. A local
    /// run's outputs are listed from its archive in [`Self::dir`]. A remote
    /// run's archive isn't downloaded yet, so its outputs are
    /// [`BaselineOutputs::NotDownloaded`] until a real run downloads it.
    fn describe(
        &self,
        config: &ExecutionConfig,
        value: &CacheEntryValue,
        source: CacheHitSource,
    ) -> Option<Arc<BaselineDetails>> {
        if self.file_check != FileCheck::AllAndBaseline {
            return None;
        }
        let fingerprint = &value.post_run_fingerprint;
        // Env names compare by the platform's rules, so on Windows `FOO` in
        // `cache.env` and a tool's `getEnv('foo')` are one name.
        let mut envs: Vec<Str> = config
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
                PathFingerprint::Unopenable => {
                    BaselinePath::Unopenable { may_be_missing: input.may_be_missing }
                }
            };
            inputs.insert(path.clone(), recorded);
        }
        let outputs = match (source, &value.output_archive) {
            (_, None) => Some(BaselineOutputs::Listed(Vec::new())),
            (CacheHitSource::Remote, Some(_)) => Some(BaselineOutputs::NotDownloaded),
            (CacheHitSource::Local, Some(archive)) => {
                list_outputs(&self.dir.join(archive.as_str()))
            }
        };
        Some(Arc::new(BaselineDetails { envs, inputs, outputs }))
    }
}

/// The first valid entry of `checks`, the results of checking a task's
/// entries, newest first. The entries after it aren't checked. If none is
/// valid, the miss is the newest entry's.
pub(super) fn first_valid<T>(
    checks: impl IntoIterator<Item = Result<T, CacheMiss>>,
) -> Result<T, CacheMiss> {
    let mut newest_miss = None;
    for checked in checks {
        match checked {
            Ok(valid) => return Ok(valid),
            Err(miss) => {
                newest_miss.get_or_insert(miss);
            }
        }
    }
    Err(newest_miss.unwrap_or(CacheMiss::NotFound))
}

impl ExecutionConfig {
    /// Every difference between this stored config and `current`: the spawn
    /// fingerprint, then the input and output configuration. Explains a miss
    /// that found the task's previous entry with this config.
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
pub(super) mod tests {
    use vt_graph::config::ResolvedGlobConfig;

    use super::{
        super::{entries::tests::cache_value, remote::tests::execution_config},
        *,
    };

    /// A validation with no envs and `globbed_inputs` as the current inputs.
    pub fn validation(globbed_inputs: BTreeMap<RelativePathBuf, u64>) -> Validation {
        let dir = vt_path::current_dir().unwrap();
        Validation {
            reader: Arc::default(),
            unfiltered_envs: Arc::default(),
            globbed_inputs: Arc::new(globbed_inputs),
            input_negative_globs: Arc::default(),
            workspace_root: Arc::from(dir.clone()),
            cache_root: None,
            file_check: FileCheck::First,
            dir,
        }
    }

    #[test]
    fn entries_after_the_first_valid_one_are_not_checked() {
        let mut checks = [Err(CacheMiss::NotFound), Ok(2), Ok(1)].into_iter();
        assert_eq!(first_valid(checks.by_ref()).unwrap(), 2);
        assert_eq!(checks.len(), 1);
    }

    /// Without `-v`, the file check stops at the first changed explicit
    /// input; with it, every one is listed in path order.
    #[test]
    fn every_changed_explicit_input_is_listed_when_checking_all() {
        let rel = |path| RelativePathBuf::new(path).unwrap();
        let config = execution_config(ResolvedGlobConfig::default_auto());
        let current = BTreeMap::from([(rel("a.txt"), 2), (rel("c.txt"), 1)]);
        let check = |file_check| {
            let value = CacheEntryValue {
                globbed_inputs: BTreeMap::from([(rel("a.txt"), 1), (rel("b.txt"), 1)]),
                ..cache_value()
            };
            let validation = Validation { file_check, ..validation(current.clone()) };
            match validation.check(&config, value, CacheHitSource::Remote) {
                Err(CacheMiss::Changed(comparison)) => comparison,
                checked => panic!("expected changes, got {checked:?}"),
            }
        };
        let file = |kind, path| Change::File { kind, path: rel(path) };

        let first = check(FileCheck::First);
        assert_eq!(first.changes, [file(InputChangeKind::ContentModified, "a.txt")]);
        assert!(first.changes_partial);
        let all = check(FileCheck::All);
        assert_eq!(
            all.changes,
            [
                file(InputChangeKind::ContentModified, "a.txt"),
                file(InputChangeKind::Removed, "b.txt"),
                file(InputChangeKind::Added, "c.txt"),
            ]
        );
        assert!(!all.changes_partial);
    }

    /// A listed folder that gains an entry whose name isn't a valid path is
    /// itself reported as changed. Only Unix allows a `\` in a file name, so
    /// only Unix can test it.
    #[cfg(unix)]
    #[test]
    fn folder_entry_that_cannot_be_named_is_a_change_of_the_folder() {
        use crate::session::execute::fingerprint::{
            DirListing, InferredInput, PathFingerprint, PostRunFingerprint,
        };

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
            ..cache_value()
        };
        let validation = Validation {
            workspace_root: Arc::from(workspace_root),
            file_check: FileCheck::All,
            ..validation(BTreeMap::new())
        };

        let mut changes = validation.validate(&value);
        changes.sort_by(|a, b| a.order_key().cmp(&b.order_key()));
        assert_eq!(
            changes,
            [
                Change::File { kind: InputChangeKind::ContentModified, path: rel("dir") },
                Change::File { kind: InputChangeKind::Added, path: rel("dir/a.txt") },
            ]
        );
    }
}
