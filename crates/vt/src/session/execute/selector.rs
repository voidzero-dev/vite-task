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
    sync::Arc,
    time::Instant,
};

use rayon::iter::{IntoParallelRefIterator, ParallelIterator};
use serde::Serialize;
use vt_glob::path::PathGlobSet;
use vt_path::{AbsolutePath, RelativePathBuf};
use vt_str::Str;
use wincode::{SchemaRead, SchemaWrite};

use super::fingerprint::{
    PathFingerprint, PathRead, PostRunFingerprint, SeenPaths, leave_out_excluded_entries,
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
/// selectors share most of their paths, so each path is fingerprinted once,
/// and a file that the task's input globs matched keeps the hash it got
/// before the lookup (see [`SeenPaths`]).
pub struct Observer {
    /// The task's input negative globs, which leave entries out of listings.
    pub input_negative_globs: Arc<PathGlobSet<'static>>,
    pub workspace_root: Arc<AbsolutePath>,
    /// Workspace-relative task cache root, left out of listings.
    pub cache_root: Option<RelativePathBuf>,
    /// The paths read so far, before a selector's ignored entries are left
    /// out of a listing.
    seen: SeenPaths,
}

impl Observer {
    /// An observer for a lookup whose input globs matched `globbed_inputs`
    /// under `workspace_root`, each with its content hash.
    pub fn new(
        input_negative_globs: Arc<PathGlobSet<'static>>,
        workspace_root: Arc<AbsolutePath>,
        cache_root: Option<RelativePathBuf>,
        globbed_inputs: Arc<BTreeMap<RelativePathBuf, u64>>,
    ) -> Self {
        Self {
            input_negative_globs,
            workspace_root,
            cache_root,
            seen: SeenPaths::with_hashed(globbed_inputs),
        }
    }

    /// The paths this observer has read, for the checks of the same lookup
    /// that read them again.
    pub const fn seen(&self) -> &SeenPaths {
        &self.seen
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
        let mut fingerprint = self.seen.fingerprint(
            &self.workspace_root,
            relative_path,
            PathRead { read_dir_entries },
        )?;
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
    use vt_path::AbsolutePathBuf;

    use super::{
        super::glob::{compute_globbed_inputs, file_hashes},
        *,
    };

    fn reading(path: &str) -> Selector {
        Selector { paths: [(RelativePathBuf::new(path).unwrap(), PathSelector::Read)].into() }
    }

    /// The task's input globs match `optional.txt`, which is hashed before
    /// the lookup starts. The task also looked for the file, so its
    /// selectors name it. The lookup takes the glob's hash for it, and
    /// hashes a file that no glob matches once for all its selectors.
    #[test]
    fn a_lookup_hashes_a_file_once_whether_a_glob_or_a_selector_names_it() {
        let tmp = tempfile::TempDir::new().unwrap();
        let root = AbsolutePathBuf::new(tmp.path().to_path_buf()).unwrap();
        let rel = |path| RelativePathBuf::new(path).unwrap();
        std::fs::write(root.join("optional.txt"), "present").unwrap();
        std::fs::write(root.join("dep.js"), "dep").unwrap();
        let globs = [Str::from("*.txt")].into();
        let globbed = compute_globbed_inputs(&root, &globs, &BTreeSet::new()).unwrap();
        assert_eq!(globbed.keys().collect::<Vec<_>>(), [&rel("optional.txt")]);
        let hash = globbed[&rel("optional.txt")];

        let observer = Observer::new(
            Arc::new(PathGlobSet::default()),
            Arc::from(&*root),
            None,
            Arc::new(globbed),
        );
        // Two candidate selectors of one lookup, and a path a later run
        // listed where an earlier one read it.
        let both = Selector {
            paths: [(rel("optional.txt"), PathSelector::Read), (rel("dep.js"), PathSelector::Read)]
                .into(),
        };
        let listed = PathSelector::List { ignored_entries: BTreeSet::new() };
        let listing = Selector {
            paths: [(rel("optional.txt"), listed.clone()), (rel("dep.js"), listed)].into(),
        };
        for selector in [&both, &reading("optional.txt"), &listing, &both] {
            let fingerprints = observer.observe(selector).unwrap();
            assert_eq!(
                fingerprints.paths[&rel("optional.txt")],
                PathFingerprint::FileContentHash(hash)
            );
        }
        assert_eq!(file_hashes(&root.join("optional.txt")), 1);
        // Once for the selectors that read it, and once for the one that
        // lists it.
        assert_eq!(file_hashes(&root.join("dep.js")), 2);

        // The next lookup starts over.
        let next = Observer::new(
            Arc::new(PathGlobSet::default()),
            Arc::from(&*root),
            None,
            Arc::default(),
        );
        next.observe(&both).unwrap();
        assert_eq!(file_hashes(&root.join("optional.txt")), 2);
        assert_eq!(file_hashes(&root.join("dep.js")), 3);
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
