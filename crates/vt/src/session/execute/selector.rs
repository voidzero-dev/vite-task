//! Selectors and observations, the two halves of a post-run fingerprint.
//!
//! A [`Selector`] names what a task depends on: the paths it read, listed or
//! looked for, and the envs its tools asked for. [`Observations`] are what
//! those hold in one workspace at one time. A selector from an earlier run,
//! observed now, gives the key under which a matching result is stored.

use std::{
    collections::{BTreeMap, BTreeSet},
    ffi::OsStr,
    sync::{Arc, Mutex, PoisonError},
    time::Instant,
};

use rayon::iter::{IntoParallelRefIterator, ParallelIterator};
use rustc_hash::FxHashMap;
use serde::Serialize;
use vt_casefold::EnvName;
use vt_glob::path::PathGlobSet;
use vt_path::{AbsolutePath, RelativePathBuf};
use vt_plan::cache_metadata::EnvValueHash;
use vt_str::Str;
use wincode::{SchemaRead, SchemaWrite};

use super::fingerprint::{
    PathFingerprint, PathRead, PostRunFingerprint, TrackedEnvQuery, fingerprint_path,
    leave_out_excluded_entries, match_env_query,
};

/// What a task depends on, without the values: the same for every run of the
/// task that reads the same paths and asks for the same envs.
#[derive(Debug, Default, Clone, PartialEq, Eq, SchemaWrite, SchemaRead, Serialize)]
pub struct Selector {
    /// The paths the task read, listed or looked for, relative to the
    /// workspace root. Paths the task wrote and then read are left out: a
    /// later run may find them missing, so the result checks them instead.
    pub paths: BTreeMap<RelativePathBuf, PathSelector>,
    /// The env names runner-aware tools read with `tracked: true`.
    pub envs: BTreeSet<Str>,
    /// The env queries runner-aware tools made with `tracked: true`.
    pub env_queries: BTreeSet<TrackedEnvQuery>,
}

/// How a selector's path is observed.
#[derive(Debug, Clone, PartialEq, Eq, SchemaWrite, SchemaRead, Serialize)]
pub enum PathSelector {
    /// Its content if it's a file, or only that it's a folder or missing.
    Read,
    /// Its entries if it's a folder, without `ignored_entries`, the names a
    /// later run may find missing or present.
    List { ignored_entries: BTreeSet<Str> },
}

impl Selector {
    /// The selector of the run that left `fingerprint`.
    pub fn of(fingerprint: &PostRunFingerprint) -> Self {
        let paths = fingerprint
            .inferred_inputs
            .iter()
            .filter(|(_, input)| !input.may_be_missing)
            .map(|(path, input)| {
                let selector = match &input.fingerprint {
                    PathFingerprint::Folder(Some(listing)) => {
                        PathSelector::List { ignored_entries: listing.ignored_entries.clone() }
                    }
                    PathFingerprint::NotFound
                    | PathFingerprint::FileContentHash(_)
                    | PathFingerprint::Folder(None) => PathSelector::Read,
                };
                (path.clone(), selector)
            })
            .collect();
        Self {
            paths,
            envs: fingerprint.tracked_envs.keys().cloned().collect(),
            env_queries: fingerprint.tracked_env_queries.keys().cloned().collect(),
        }
    }

    /// Whether the task depends on nothing but its input globs.
    pub fn is_empty(&self) -> bool {
        self.paths.is_empty() && self.envs.is_empty() && self.env_queries.is_empty()
    }

    /// Whether every path stays in the workspace when joined to its root: it
    /// has no `..`, root or drive component. A run records only such paths.
    /// A selector from the remote cache that names another kind would have
    /// the lookup read files outside the workspace.
    pub fn is_confined(&self) -> bool {
        self.paths.keys().all(|path| {
            path.as_path()
                .components()
                .all(|component| matches!(component, std::path::Component::Normal(_)))
        })
    }
}

/// What a selector's paths and envs hold. Two runs of a task with equal
/// observations of one selector, and equal input glob matches, read the same
/// values.
#[derive(Debug, Default, PartialEq, Eq, SchemaWrite)]
pub struct Observations {
    pub paths: BTreeMap<RelativePathBuf, PathFingerprint>,
    pub envs: BTreeMap<Str, Option<EnvValueHash>>,
    pub env_queries: BTreeMap<TrackedEnvQuery, BTreeMap<Str, EnvValueHash>>,
}

impl Observations {
    /// What the run that left `fingerprint` observed of its own selector.
    pub fn recorded(fingerprint: &PostRunFingerprint) -> Self {
        Self {
            paths: fingerprint
                .inferred_inputs
                .iter()
                .filter(|(_, input)| !input.may_be_missing)
                .map(|(path, input)| (path.clone(), input.fingerprint.clone()))
                .collect(),
            envs: fingerprint.tracked_envs.clone(),
            env_queries: fingerprint.tracked_env_queries.clone(),
        }
    }
}

/// Observes selectors in the current workspace. One lookup's candidate
/// selectors share most of their paths, so each path is fingerprinted once.
pub struct Observer {
    /// The execution's `CacheMetadata::unfiltered_envs`.
    pub unfiltered_envs: Arc<FxHashMap<EnvName<Arc<OsStr>>, Arc<OsStr>>>,
    /// The task's input negative globs, which leave entries out of listings.
    pub input_negative_globs: Arc<PathGlobSet<'static>>,
    pub workspace_root: Arc<AbsolutePath>,
    /// Workspace-relative task cache root, left out of listings.
    pub cache_root: Option<RelativePathBuf>,
    /// Fingerprints by path and by whether a folder's entries are read,
    /// before a selector's ignored entries are left out.
    seen: Mutex<FxHashMap<(RelativePathBuf, bool), PathFingerprint>>,
}

impl Observer {
    pub fn new(
        unfiltered_envs: Arc<FxHashMap<EnvName<Arc<OsStr>>, Arc<OsStr>>>,
        input_negative_globs: Arc<PathGlobSet<'static>>,
        workspace_root: Arc<AbsolutePath>,
        cache_root: Option<RelativePathBuf>,
    ) -> Self {
        Self {
            unfiltered_envs,
            input_negative_globs,
            workspace_root,
            cache_root,
            seen: Mutex::new(FxHashMap::default()),
        }
    }

    /// What `selector` holds now. `None` when a tracked query matches an env
    /// whose value isn't UTF-8: no recorded run observed that, so no result
    /// matches.
    ///
    /// # Errors
    ///
    /// Returns an error if a path can't be fingerprinted, or if a tracked env
    /// is set to a value that isn't UTF-8.
    #[tracing::instrument(level = "debug", skip_all)]
    pub fn observe(&self, selector: &Selector) -> anyhow::Result<Option<Observations>> {
        let start = Instant::now();
        let mut envs = BTreeMap::new();
        for name in &selector.envs {
            let value = self
                .unfiltered_envs
                .get(EnvName::from_ref(OsStr::new(name.as_str())))
                .map(|value| {
                    let value = value.to_str().ok_or_else(|| {
                        anyhow::anyhow!("tracked env value for {name} is not valid UTF-8")
                    })?;
                    anyhow::Ok(EnvValueHash::new(value))
                })
                .transpose()?;
            envs.insert(name.clone(), value);
        }
        let mut env_queries = BTreeMap::new();
        for query in &selector.env_queries {
            let matches = match_env_query(query, &self.unfiltered_envs)?;
            if !matches.non_utf8_values.is_empty() {
                return Ok(None);
            }
            env_queries.insert(query.clone(), matches.values);
        }

        // Rayon's threads don't run in this thread's span, so the per-path
        // events name it as their parent, which keeps them under the task.
        let span = tracing::Span::current();
        let paths = selector
            .paths
            .par_iter()
            .map(|(relative_path, path_selector)| {
                let fingerprint = self.observe_path(relative_path, path_selector)?;
                tracing::trace!(
                    parent: &span,
                    path = relative_path.as_str(),
                    "observed a selector path"
                );
                Ok((relative_path.clone(), fingerprint))
            })
            .collect::<anyhow::Result<BTreeMap<_, _>>>()?;
        tracing::debug!(
            paths = paths.len(),
            elapsed = ?start.elapsed(),
            "observed a selector"
        );
        Ok(Some(Observations { paths, envs, env_queries }))
    }

    fn observe_path(
        &self,
        relative_path: &RelativePathBuf,
        path_selector: &PathSelector,
    ) -> anyhow::Result<PathFingerprint> {
        let read_dir_entries = matches!(path_selector, PathSelector::List { .. });
        let key = (relative_path.clone(), read_dir_entries);
        let seen = self.seen.lock().unwrap_or_else(PoisonError::into_inner).get(&key).cloned();
        let mut fingerprint = if let Some(seen) = seen {
            seen
        } else {
            let full_path = Arc::<AbsolutePath>::from(self.workspace_root.join(relative_path));
            let fingerprint = fingerprint_path(&full_path, PathRead { read_dir_entries })?;
            self.seen
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .insert(key, fingerprint.clone());
            fingerprint
        };
        // The ignored entries may be missing or present, so the listing
        // records and leaves out the same names as the run that made the
        // selector did, along with built-in ignored paths and the entries the
        // input negative globs exclude.
        if let (PathFingerprint::Folder(Some(listing)), PathSelector::List { ignored_entries }) =
            (&mut fingerprint, path_selector)
        {
            listing.ignored_entries.clone_from(ignored_entries);
            leave_out_excluded_entries(
                listing,
                relative_path,
                &self.input_negative_globs,
                self.cache_root.as_deref(),
            );
        }
        Ok(fingerprint)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn reading(path: &str) -> Selector {
        Selector {
            paths: [(RelativePathBuf::new(path).unwrap(), PathSelector::Read)].into(),
            ..Selector::default()
        }
    }

    /// A selector from the remote cache may name any path. One that leaves
    /// the workspace isn't observed.
    #[test]
    fn a_selector_that_leaves_the_workspace_is_not_confined() {
        assert!(Selector::default().is_confined());
        assert!(reading("src/a.txt").is_confined());
        assert!(reading("").is_confined());
        assert!(!reading("../outside.txt").is_confined());
        assert!(!reading("src/../../outside.txt").is_confined());
    }
}
