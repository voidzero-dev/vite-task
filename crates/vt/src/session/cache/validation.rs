//! Cache entry validation and fallback diagnostics, independent of storage.

use std::{collections::BTreeMap, ffi::OsStr, sync::Arc};

use rustc_hash::{FxHashMap, FxHashSet};
use vt_casefold::EnvName;
use vt_glob::path::PathGlobSet;
use vt_path::{AbsolutePath, RelativePathBuf};
use vt_plan::cache_metadata::SpawnFingerprint;
use vt_str::Str;

use super::{
    BaselineDetails, BaselinePath, CacheEntry, CacheEntryValue, CacheMiss, Change, Comparison,
    EnvMismatch, EnvSource, ExecutionConfig, FileCheck, InputChangeKind,
};
use crate::session::execute::{
    fingerprint::PathFingerprint, fingerprint_reader::FingerprintReader,
};

/// What a lookup validates entries against: the execution's current config,
/// envs and explicit inputs, and the files under the workspace root. It owns
/// all of them, so that entries can be checked off the scheduler's thread.
#[derive(Clone)]
pub(super) struct Validation {
    pub config: Arc<ExecutionConfig>,
    pub reader: Arc<FingerprintReader>,
    /// The execution's `CacheMetadata::unfiltered_envs`.
    pub unfiltered_envs: Arc<FxHashMap<EnvName<Arc<OsStr>>, Arc<OsStr>>>,
    pub globbed_inputs: Arc<BTreeMap<RelativePathBuf, u64>>,
    /// Leave paths out of listings, as `config`'s input config says.
    pub input_negative_globs: Arc<PathGlobSet<'static>>,
    pub workspace_root: Arc<AbsolutePath>,
    /// Workspace-relative task cache root, left out of directory listings.
    pub cache_root: Option<RelativePathBuf>,
    /// How many changed files the miss lists.
    pub file_check: FileCheck,
}

/// Why an entry isn't a hit.
#[derive(Debug)]
pub(super) enum EntryMiss {
    /// The entry has another config, so nothing else of it was checked.
    OtherConfig(Comparison),
    /// The entry has the current config, but something else changed, or it
    /// can't be read.
    Invalid(CacheMiss),
}

impl Validation {
    /// Check whether `entry` is valid: its config first, then the rest of what
    /// it depends on, looking for as many changed files as `file_check` says.
    /// It reads the entry's inputs, so lookups call it off the scheduler's
    /// thread.
    pub(super) fn check(&self, entry: &CacheEntry, file_check: FileCheck) -> Result<(), EntryMiss> {
        let CacheEntry { config, value } = entry;
        if *config != *self.config {
            return Err(EntryMiss::OtherConfig(Comparison::of_config(config, &self.config)));
        }
        let changes = self.validate(value, file_check);
        if changes.is_empty() {
            return Ok(());
        }
        // Without `-v`, the file check stops at the first changed file.
        let partial = file_check == FileCheck::First
            && changes.iter().any(|change| matches!(change, Change::File { .. }));
        let comparison = Comparison::new(changes, Some(value.duration), partial)
            .with_baseline(Self::describe(entry, file_check));
        Err(EntryMiss::Invalid(CacheMiss::Changed(comparison)))
    }

    /// Compare the entry `value` with the current execution: explicit inputs,
    /// then inferred inputs, and tracked env values. Returns every env change
    /// and, with [`FileCheck::First`], the first changed file found, or
    /// otherwise every changed file. Nothing when the entry is valid. What
    /// can't be read isn't what was recorded, so it's a change, not an error.
    fn validate(&self, value: &CacheEntryValue, file_check: FileCheck) -> Vec<Change> {
        // Without `-v`, the first changed file is enough to know it's a miss.
        let limit = if file_check == FileCheck::First { 1 } else { usize::MAX };
        let mut changes = globbed_input_changes(&value.globbed_inputs, &self.globbed_inputs, limit);
        if changes.is_empty() || file_check != FileCheck::First {
            changes.extend(value.post_run_fingerprint.input_changes(
                &self.reader,
                &self.workspace_root,
                &self.input_negative_globs,
                self.cache_root.as_deref(),
                file_check,
            ));
        }
        changes.extend(value.post_run_fingerprint.env_changes(&self.unfiltered_envs));
        changes
    }

    /// With [`FileCheck::AllAndBaseline`], what `vp run -vv` shows of the
    /// cached run `entry`.
    pub(super) fn describe(
        entry: &CacheEntry,
        file_check: FileCheck,
    ) -> Option<Arc<BaselineDetails>> {
        if file_check != FileCheck::AllAndBaseline {
            return None;
        }
        let CacheEntry { config, value } = entry;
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
        let outputs = value.outputs.clone().unwrap_or_default();
        Some(Arc::new(BaselineDetails { envs, inputs, outputs }))
    }
}

/// Why a lookup misses, picked from why each entry checked, newest first, isn't
/// a hit. It's the newest entry's with the current config, which says which
/// file or env changed. If all have other configs, the newest one says how the
/// config changed.
#[derive(Default)]
pub(super) struct MissReason {
    invalid: Option<CacheMiss>,
    other_config: Option<Comparison>,
}

impl MissReason {
    /// How far to check the next entry. Once the reason is known, its changes
    /// aren't reported, so the first one is enough.
    pub(super) const fn file_check(&self, validation: &Validation) -> FileCheck {
        if self.invalid.is_some() { FileCheck::First } else { validation.file_check }
    }

    /// Add why the next entry isn't a hit.
    pub(super) fn add(&mut self, miss: EntryMiss) {
        match miss {
            EntryMiss::Invalid(miss) => {
                self.invalid.get_or_insert(miss);
            }
            EntryMiss::OtherConfig(comparison) => {
                self.other_config.get_or_insert(comparison);
            }
        }
    }

    pub(super) fn into_miss(self) -> CacheMiss {
        self.invalid
            .or_else(|| self.other_config.map(CacheMiss::Changed))
            .unwrap_or(CacheMiss::NotFound)
    }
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

    /// A validation with no envs, the default config and `globbed_inputs` as the
    /// current inputs.
    pub fn validation(globbed_inputs: BTreeMap<RelativePathBuf, u64>) -> Validation {
        Validation {
            config: Arc::new(execution_config(ResolvedGlobConfig::default_auto())),
            reader: Arc::default(),
            unfiltered_envs: Arc::default(),
            globbed_inputs: Arc::new(globbed_inputs),
            input_negative_globs: Arc::default(),
            workspace_root: Arc::from(vt_path::current_dir().unwrap()),
            cache_root: None,
            file_check: FileCheck::First,
        }
    }

    #[test]
    fn newest_entry_with_the_current_config_explains_the_miss() {
        let changed = |change| Comparison::new(vec![change], None, false);
        let other_config = |change| EntryMiss::OtherConfig(changed(change));
        let invalid = |change| EntryMiss::Invalid(CacheMiss::Changed(changed(change)));
        let file = |path| Change::File {
            kind: InputChangeKind::ContentModified,
            path: RelativePathBuf::new(path).unwrap(),
        };
        let miss = |entries: Vec<_>| {
            let mut reason = MissReason::default();
            for entry in entries {
                reason.add(entry);
            }
            reason.into_miss()
        };
        let reason = |entries| match miss(entries) {
            CacheMiss::Changed(comparison) => comparison.changes,
            miss => panic!("expected a changed entry, got {miss:?}"),
        };

        let configs =
            || vec![other_config(Change::InputConfig), other_config(Change::OutputConfig)];
        assert_eq!(reason(configs()), [Change::InputConfig]);
        let mut checks = configs();
        checks.extend([invalid(file("new.txt")), invalid(file("old.txt"))]);
        assert_eq!(reason(checks), [file("new.txt")]);
        assert!(matches!(miss(Vec::new()), CacheMiss::NotFound));
    }

    /// Without `-v`, the file check stops at the first changed explicit
    /// input; with it, every one is listed in path order.
    #[test]
    fn every_changed_explicit_input_is_listed_when_checking_all() {
        let rel = |path| RelativePathBuf::new(path).unwrap();
        let current = BTreeMap::from([(rel("a.txt"), 2), (rel("c.txt"), 1)]);
        let check = |file_check| {
            let value = CacheEntryValue {
                globbed_inputs: BTreeMap::from([(rel("a.txt"), 1), (rel("b.txt"), 1)]),
                ..cache_value()
            };
            let validation = validation(current.clone());
            let entry = CacheEntry { config: ExecutionConfig::clone(&validation.config), value };
            match validation.check(&entry, file_check) {
                Err(EntryMiss::Invalid(CacheMiss::Changed(comparison))) => comparison,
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

        let mut changes = validation.validate(&value, FileCheck::All);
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
