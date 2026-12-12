//! Selectors and observations: the paths a task depends on, and what they
//! hold.
//!
//! A [`Selector`] names the paths a task read, listed or looked for.
//! [`Observations`] are what those hold in one workspace at one time. A
//! selector from an earlier run, observed now, gives the key under which a
//! matching result is stored.
//!
//! The envs a task's tools asked for are in neither. A result records them,
//! and a lookup compares them with the current ones once it has the result
//! (see `CacheEntryValue::check`). A selector that listed them would make a
//! task that names its inputs depend on an index: Vite asks for every
//! `VITE_*`, so its selector would never be the empty one.

use std::{
    collections::{BTreeMap, BTreeSet},
    sync::{Arc, Mutex, PoisonError},
    time::Instant,
};

use rayon::iter::{IntoParallelRefIterator, ParallelIterator};
use rustc_hash::FxHashMap;
use serde::Serialize;
use vt_glob::path::PathGlobSet;
use vt_path::{AbsolutePath, RelativePathBuf};
use vt_str::Str;
use wincode::{SchemaRead, SchemaWrite};

use super::fingerprint::{
    PathFingerprint, PathRead, PostRunFingerprint, fingerprint_path, leave_out_excluded_entries,
};

/// The paths a task depends on, without what they hold: the same for every
/// run of the task that reads the same paths.
#[derive(Debug, Default, Clone, PartialEq, Eq, SchemaWrite, SchemaRead, Serialize)]
pub struct Selector {
    /// The paths the task read, listed or looked for, relative to the
    /// workspace root. Paths the task wrote and then read are left out: a
    /// later run may find them missing, so the result checks them instead.
    pub paths: BTreeMap<RelativePathBuf, PathSelector>,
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
        Self { paths }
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

/// What a selector's paths hold. Two runs of a task with equal observations
/// of one selector, and equal input glob matches, read the same files.
#[derive(Debug, Default, PartialEq, Eq, SchemaWrite)]
pub struct Observations {
    pub paths: BTreeMap<RelativePathBuf, PathFingerprint>,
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
        }
    }
}

/// Observes selectors in the current workspace. One lookup's candidate
/// selectors share most of their paths, so each path is fingerprinted once.
pub struct Observer {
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
        input_negative_globs: Arc<PathGlobSet<'static>>,
        workspace_root: Arc<AbsolutePath>,
        cache_root: Option<RelativePathBuf>,
    ) -> Self {
        Self {
            input_negative_globs,
            workspace_root,
            cache_root,
            seen: Mutex::new(FxHashMap::default()),
        }
    }

    /// What `selector` holds now.
    ///
    /// # Errors
    ///
    /// Returns an error if a path can't be fingerprinted.
    #[tracing::instrument(level = "debug", skip_all)]
    pub fn observe(&self, selector: &Selector) -> anyhow::Result<Observations> {
        let start = Instant::now();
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
        Ok(Observations { paths })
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
        Selector { paths: [(RelativePathBuf::new(path).unwrap(), PathSelector::Read)].into() }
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
