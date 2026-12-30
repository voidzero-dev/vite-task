//! What the folders a task listed held when it listed them.
//!
//! Inputs are fingerprinted after the task ran, but another task, such as a
//! build that makes `dist` in the folder a linter lists, can add an entry after
//! the task listed the folder. If the listing was recorded with it, the task
//! would run again on every clean checkout, and its result would be replayed
//! once the entry is there, which the task never saw.
//!
//! fspy reports when a folder last changed as of each time the task listed it.
//! [`FingerprintReader`] has listed many of those folders too, for the lookup
//! before the task ran. If the folder had last changed at the same time then,
//! that listing is what the task saw, however the folder changed before and
//! after. Otherwise there's no telling what it saw, and the folder is recorded
//! as the task left it.

use std::sync::{Arc, OnceLock};

use rustc_hash::FxHashSet;
use vt_path::{AbsolutePath, RelativePath, RelativePathBuf};

use super::{
    file_version::FileVersion,
    fingerprint::{DirListing, PathRead},
    fingerprint_reader::FingerprintReader,
    rebuildable::Rebuildable,
};
use crate::collections::HashMap;

/// The folders a task listed, relative to the workspace root.
#[derive(Debug)]
pub struct ListedFolders {
    /// When each folder last changed, as of each time the task listed it, or
    /// `None` for a time that isn't known.
    listings: HashMap<RelativePathBuf, FxHashSet<Option<i64>>>,
    /// Every path the task read, before input exclusions are applied.
    reads: HashMap<RelativePathBuf, PathRead>,
    /// Every path the task moved something away from. Another task can have put
    /// something there again.
    moved: FxHashSet<RelativePathBuf>,
    /// The paths the task accessed and the folders above them, found when
    /// first needed.
    accessed: OnceLock<FxHashSet<RelativePathBuf>>,
}

impl ListedFolders {
    pub const fn new(
        listings: HashMap<RelativePathBuf, FxHashSet<Option<i64>>>,
        reads: HashMap<RelativePathBuf, PathRead>,
        moved: FxHashSet<RelativePathBuf>,
    ) -> Self {
        Self { listings, reads, moved, accessed: OnceLock::new() }
    }

    /// Leaves out of `listing`, a listing of the folder `dir` at `full_path`
    /// from after the run, the entries that weren't there any time the task
    /// listed the folder. An entry stays if the task accessed it, or something
    /// in it, some other way. `rebuildable` has the paths that the task wrote.
    ///
    /// An entry that the task saw and that is gone after the run isn't put
    /// back: deleting isn't tracked, so the task may have deleted it itself, as
    /// a bundler does with its earlier output.
    pub fn leave_out_later_entries(
        &self,
        listing: &mut DirListing,
        dir: &RelativePath,
        full_path: &Arc<AbsolutePath>,
        reader: &FingerprintReader,
        rebuildable: &Rebuildable,
    ) {
        let Some(changed) = self.listings.get(dir) else {
            return;
        };
        // Mostly, the folder hasn't changed since. If it has and that doesn't show,
        // its file system doesn't keep the times of folders, so there's no telling
        // which version `reader` has listed.
        let changed_now = FileVersion::of_path(full_path).and_then(FileVersion::change_time);
        if changed_now.is_none() || changed.contains(&changed_now) {
            return;
        }
        let mut later: FxHashSet<_> = listing.entries.keys().cloned().collect();
        for listed in changed {
            let is_known = listed.is_some_and(|changed| {
                reader.with_listing(full_path, changed, |seen| {
                    later.retain(|name| !seen.contains_key(name));
                })
            });
            if !is_known || later.is_empty() {
                return;
            }
        }
        let accessed = self.accessed.get_or_init(|| self.accessed_paths(rebuildable));
        listing.entries.retain(|name, _| {
            !later.contains(name)
                || RelativePathBuf::new(name.as_str())
                    .is_ok_and(|name| accessed.contains(&dir.join(name)))
        });
    }

    fn accessed_paths(&self, rebuildable: &Rebuildable) -> FxHashSet<RelativePathBuf> {
        let mut accessed = FxHashSet::default();
        for path in self
            .reads
            .keys()
            .chain(&self.moved)
            .chain(rebuildable.written())
            .chain(rebuildable.mkdirs())
        {
            let mut path = Some(path.as_relative_path());
            // A folder already reached from another path has its parents too.
            while let Some(current) = path
                && !accessed.contains(current)
            {
                accessed.insert(current.to_relative_path_buf());
                path = current.parent();
            }
        }
        accessed
    }
}

#[cfg(test)]
mod tests {
    use std::fs;

    use tempfile::TempDir;
    use vt_str::Str;

    use super::*;
    use crate::session::execute::fingerprint::PathFingerprint;

    const ENTRIES: PathRead = PathRead { read_dir_entries: true };

    /// The folder `pkg` of a workspace, which other tasks change while a task
    /// that lists it runs.
    struct Workspace {
        _dir: TempDir,
        pkg: Arc<AbsolutePath>,
        reader: FingerprintReader,
    }

    impl Workspace {
        fn new(entries: &[&str]) -> Self {
            let dir = TempDir::new().unwrap();
            let pkg: Arc<AbsolutePath> = AbsolutePath::new(dir.path()).unwrap().join("pkg").into();
            fs::create_dir(&*pkg).unwrap();
            let workspace = Self { _dir: dir, pkg, reader: FingerprintReader::default() };
            workspace.add(entries);
            workspace
        }

        fn add(&self, entries: &[&str]) {
            for entry in entries {
                fs::create_dir(self.pkg.join(entry)).unwrap();
            }
        }

        fn remove(&self, entry: &str) {
            fs::remove_dir(self.pkg.join(entry)).unwrap();
        }

        /// A lookup lists `pkg`, once the clock has ticked since its last change.
        fn look_up(&self) {
            while FileVersion::of_path(&self.pkg)
                .unwrap()
                .changed_before(FileVersion::clock().unwrap())
                .is_none()
            {}
            self.reader.fingerprint_path(&self.pkg, ENTRIES).unwrap();
        }

        /// The task lists `pkg`: when it last changed, as fspy reports it.
        fn list(&self) -> Option<i64> {
            FileVersion::of_path(&self.pkg).unwrap().change_time()
        }

        /// The entries of `pkg` that are recorded after a task that listed it
        /// as `listings` say, and that also read `reads` and wrote `written`.
        fn recorded(&self, listings: &[Option<i64>], reads: &[&str], written: &[&str]) -> Vec<Str> {
            self.recorded_after_move(listings, reads, written, &[])
        }

        /// [`Self::recorded`], for a task that also moved the paths `moved` away.
        fn recorded_after_move(
            &self,
            listings: &[Option<i64>],
            reads: &[&str],
            written: &[&str],
            moved: &[&str],
        ) -> Vec<Str> {
            let rel = |path: &str| RelativePathBuf::new(path).unwrap();
            let listed_folders = ListedFolders::new(
                HashMap::from([(rel("pkg"), listings.iter().copied().collect())]),
                std::iter::once((rel("pkg"), ENTRIES))
                    .chain(
                        reads.iter().map(|path| (rel(path), PathRead { read_dir_entries: false })),
                    )
                    .collect(),
                moved.iter().map(|path| rel(path)).collect(),
            );
            let rebuildable = Rebuildable::new(
                written.iter().map(|path| rel(path)).collect(),
                FxHashSet::default(),
            );
            let PathFingerprint::Folder(Some(mut listing)) =
                self.reader.fingerprint_path(&self.pkg, ENTRIES).unwrap()
            else {
                panic!("pkg is a folder");
            };
            listed_folders.leave_out_later_entries(
                &mut listing,
                &rel("pkg"),
                &self.pkg,
                &self.reader,
                &rebuildable,
            );
            listing.entries.into_keys().collect()
        }
    }

    #[test]
    fn entry_added_after_the_task_listed_the_folder_is_left_out() {
        let workspace = Workspace::new(&["src"]);
        workspace.look_up();
        let listed = workspace.list();
        workspace.add(&["dist"]);
        // Another task's lookup lists the folder meanwhile.
        workspace.look_up();
        workspace.add(&["coverage"]);
        assert_eq!(workspace.recorded(&[listed], &[], &[]), ["src"]);
    }

    /// Its creation time is from before the task started.
    #[test]
    fn entry_moved_into_the_folder_later_is_left_out() {
        let workspace = Workspace::new(&["src"]);
        let staged = workspace.pkg.parent().unwrap().join("staged");
        fs::create_dir(&staged).unwrap();
        workspace.look_up();
        let listed = workspace.list();
        fs::rename(&staged, workspace.pkg.join("dist")).unwrap();
        assert_eq!(workspace.recorded(&[listed], &[], &[]), ["src"]);
    }

    /// Its creation time is from after the task listed the folder.
    #[test]
    fn entry_recreated_after_the_task_listed_the_folder_stays() {
        let workspace = Workspace::new(&["dist", "src"]);
        workspace.look_up();
        let listed = workspace.list();
        workspace.remove("dist");
        workspace.add(&["dist"]);
        assert_eq!(workspace.recorded(&[listed], &[], &[]), ["dist", "src"]);
    }

    #[test]
    fn entry_added_between_two_listings_stays() {
        let workspace = Workspace::new(&["src"]);
        workspace.look_up();
        let first = workspace.list();
        workspace.add(&["dist"]);
        workspace.look_up();
        let second = workspace.list();
        workspace.add(&["coverage"]);
        assert_eq!(workspace.recorded(&[first, second], &[], &[]), ["dist", "src"]);
    }

    /// The folder changed after the lookup and before the task listed it, so
    /// the task may have seen anything.
    #[test]
    fn every_entry_stays_if_the_listing_is_not_known() {
        let workspace = Workspace::new(&["src"]);
        workspace.look_up();
        let known = workspace.list();
        workspace.look_up();
        workspace.add(&["dist"]);
        let unknown = workspace.list();
        workspace.remove("dist");
        workspace.add(&["coverage"]);
        for listings in [&[unknown][..], &[known, unknown], &[None], &[known, None]] {
            assert_eq!(workspace.recorded(listings, &[], &[]), ["coverage", "src"]);
        }
    }

    #[test]
    fn entry_that_the_task_accessed_stays() {
        let workspace = Workspace::new(&["src"]);
        workspace.look_up();
        let listed = workspace.list();
        workspace.add(&["coverage", "dist", "out"]);
        assert_eq!(
            workspace.recorded(&[listed], &["pkg/dist/assets/a.js"], &["pkg/out/b.js"]),
            ["dist", "out", "src"]
        );
    }

    /// Without the entry, the task couldn't have moved it.
    #[test]
    fn entry_that_the_task_moved_away_stays() {
        let workspace = Workspace::new(&["src"]);
        workspace.look_up();
        let listed = workspace.list();
        workspace.add(&["dist"]);
        fs::rename(workspace.pkg.join("dist"), workspace.pkg.parent().unwrap().join("moved"))
            .unwrap();
        // Another task makes it again.
        workspace.add(&["dist"]);
        assert_eq!(
            workspace.recorded_after_move(&[listed], &[], &[], &["pkg/dist"]),
            ["dist", "src"]
        );
    }

    #[test]
    fn entry_that_is_gone_is_not_put_back() {
        let workspace = Workspace::new(&["src", "tmp"]);
        workspace.look_up();
        let listed = workspace.list();
        workspace.remove("tmp");
        assert_eq!(workspace.recorded(&[listed], &[], &[]), ["src"]);
    }
}
