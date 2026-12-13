//! The files a tool carries state in from run to run, and what they make of
//! a run's result.
//!
//! An incremental tool writes only the outputs whose sources changed, and
//! keeps a file that tells it which: TypeScript's build info, a linter's
//! cache. The archive of such a run holds what the run wrote and what the
//! record of its configuration still covers (see [`super::owned`]). Where
//! the record doesn't cover what the tool skipped (the store was cleaned,
//! another command rewrote a file), the archive lacks files, and a hit of
//! the result in another tree leaves a tree that no run leaves. The one sign
//! of a tool that carries state is a file its run both read and wrote.
//!
//! The rules below apply to a task whose outputs are inferred, for a run
//! that tracking recorded in full. Any other result is whole, and its
//! configuration records no state.
//!
//! # Classifying a run
//!
//! The candidates of a run are the files that are there once it is done and
//! that it both read and wrote. Any tracked read counts, a look at the
//! file's metadata included, whatever the `input` config leaves out. So does
//! any tracked write or rename, whatever the `output` config leaves out. A
//! path that the run's tools reported as an ignored output is no candidate.
//!
//! The run made a candidate, which then carried nothing into the run and is
//! a plain output, when one of these holds (see [`Candidate`]):
//!
//! - The file's creation time is later than the reference time taken before
//!   the task started (see [`Reference`]), and the run renamed nothing to
//!   the path or to a folder above it.
//! - A record of the task held the path before the run, the file was as
//!   recorded then, the record has the file's id, the file has another id
//!   now, and the run renamed nothing to the path or to a folder above it.
//!   The run removed the file and made it again. Windows hands a file made
//!   within 15 seconds of the removal of one with its name the old
//!   creation time, and still a new id.
//! - A record of the task held the path, and nothing was at the path when
//!   the run started.
//! - The run renamed a file or a folder to the path or to a folder above it,
//!   and a folder above the path, inside the workspace, was created after
//!   the reference time: nothing was at the path before.
//!
//! The state files of a run are its other candidates, and the known state
//! that it read without writing: a path that a record of the task lists as
//! a state entry, that the run read and didn't write, and that is there once
//! the run is done. These files carried something into the run.
//!
//! What this can't see:
//!
//! - A tool that removes its state file and makes it again looks as if it
//!   started from nothing.
//! - A file system without creation times leaves the file ids and the
//!   records. The first run of an incremental tool in a clean tree then
//!   counts the file it makes as state, and its result is bound.
//! - On Windows, a run that removes a file no record holds and makes it
//!   again within 15 seconds looks as if it had written the file in place:
//!   the file gets the old creation time. Its result is bound.
//! - The reference time comes from the cache directory. A workspace on a
//!   network file system whose clock runs ahead of it makes old files look
//!   new.
//!
//! # Whole and bound results
//!
//! The result of a run is whole when its archive holds every file that the
//! run's outputs go with (see [`classify`]):
//!
//! - The run has no state file.
//! - The task's `output` config has a positive glob, and its positive globs
//!   match every file the run wrote that its archive takes, and every file
//!   its configuration owned before the run, state files aside. The archive
//!   holds every file the globs match, which covers what the tool skipped.
//! - Each state file has an owner: a configuration of the task whose record
//!   held the file as recorded before the run, was whole, and had every
//!   owned file as recorded before the run. The tool then started from the
//!   complete outputs of the owner's last run or hit. The owner is the run's
//!   own configuration, whose files the archive takes, or another one, none
//!   of whose owned files is still as recorded after the run: the run wrote
//!   each of them again or removed it.
//!
//! Any other result is bound to the tree of its run. Its archive may lack
//! files that the tool skipped.
//!
//! A result names its state files, each with the hash of its content after
//! the run and whether the archive holds it, and whether it is bound.
//!
//! # What a lookup asks
//!
//! - A bound result is taken only where each of its state files is there
//!   with the recorded content, whatever the `input` config leaves out.
//!   A hit of it removes nothing: the files its archive lacks are the ones
//!   the tool skipped. It is never stored in a remote cache.
//! - A whole result is taken where each of its state files is one its
//!   archive holds, or is there with the recorded content, or is missing. A
//!   state file with other content that the restore wouldn't replace would
//!   describe other outputs than the restored ones (see [`state_changes`]).
//! - Either is refused next to state it doesn't cover: a file that the
//!   record of its configuration lists as carried state, and that is none
//!   of its state files, of the files its archive holds, of its inputs, and
//!   of the files its run left in place (see [`uncovered`]). A result
//!   stored before the cache saw the task keep state, like a build that
//!   wrote nothing right after the store was cleaned, would otherwise be
//!   unpacked next to build info it knows nothing about.

use std::{
    collections::{BTreeMap, BTreeSet},
    fmt, iter,
};

use rustc_hash::{FxHashMap, FxHashSet};
use serde::Serialize;
use vt_glob::path::PathGlobSet;
use vt_path::{RelativePath, RelativePathBuf};
use wincode::{SchemaRead, SchemaWrite};

use super::{
    Change, InputChangeKind,
    fs_facts::{FileId, Reference},
    owned::Now,
};

/// What tracking recorded of the files a run read and wrote.
#[derive(Clone, Copy)]
pub struct Tracked<'a> {
    /// The files the run both read and wrote, taken before the `input` and
    /// `output` config filter them, without the paths its tools reported as
    /// ignored outputs.
    pub read_written: &'a FxHashSet<RelativePathBuf>,
    /// Whether the run read a path without writing it.
    pub read_only: &'a dyn Fn(&RelativePathBuf) -> bool,
    /// The files the run wrote that its archive takes.
    pub outputs: &'a FxHashSet<RelativePathBuf>,
    /// The paths the run renamed a file or a folder to.
    pub rename_targets: &'a FxHashSet<RelativePathBuf>,
    /// The reference time taken before the task started, if the file system
    /// gave one.
    pub reference: Option<Reference>,
}

impl fmt::Debug for Tracked<'_> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Tracked")
            .field("read_written", self.read_written)
            .field("outputs", self.outputs)
            .field("rename_targets", self.rename_targets)
            .field("reference", &self.reference)
            .finish_non_exhaustive()
    }
}

/// How the scan before a run found the file of a record's entry.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Was {
    /// With the size and modification time the record has.
    AsRecorded,
    /// Another file, or a folder.
    Changed,
    /// Nothing was at the path.
    Gone,
}

/// An entry of a record, as the scan before a run found its file.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Held {
    pub was: Was,
    /// The file's id, as the record has it.
    pub id: Option<FileId>,
}

/// A configuration's record as the scan before a run found it, before the
/// scan dropped the entries whose files changed.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Before {
    /// Whether the record was whole.
    pub whole: bool,
    /// The files the configuration owned.
    pub files: BTreeMap<RelativePathBuf, Held>,
    /// Its state entries.
    pub state: BTreeMap<RelativePathBuf, Held>,
}

impl Before {
    /// The entries the record had for `path`: an owned file, a state entry,
    /// or both.
    fn held<'a>(&'a self, path: &RelativePathBuf) -> impl Iterator<Item = &'a Held> + use<'a> {
        self.files.get(path).into_iter().chain(self.state.get(path))
    }
}

/// A configuration of the run's task: the run's own, or a sibling.
#[derive(Debug, Clone, Copy)]
pub struct Owner<'a> {
    /// Whether it is the run's own configuration.
    pub own: bool,
    /// Its record before the run.
    pub before: &'a Before,
    /// Whether a file it owned, and that was as recorded before the run,
    /// still is after it.
    pub left_intact: bool,
}

impl Owner<'_> {
    /// Whether the configuration owns the state file `path`: the tool
    /// started from the complete outputs of its last run or hit, and the
    /// archive of the run holds whatever is left of them.
    fn vouches_for(&self, path: &RelativePathBuf) -> bool {
        self.before.held(path).any(|held| held.was == Was::AsRecorded)
            && self.before.whole
            && self.before.files.values().all(|held| held.was == Was::AsRecorded)
            && (self.own || !self.left_intact)
    }
}

/// What tells whether a run made a candidate.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Candidate {
    /// Its creation time is later than the run's reference time.
    pub created_in_run: bool,
    /// The run renamed a file or a folder to the path or to a folder above
    /// it. A renamed file keeps its creation time and its id, so neither
    /// tells what was at the path before.
    pub renamed: bool,
    /// A folder above the path, inside the workspace, was created after the
    /// run's reference time.
    pub in_new_folder: bool,
    /// The file's id now.
    pub id: Option<FileId>,
}

impl Candidate {
    /// Whether the run made the file at `path`, so that it carried nothing
    /// into the run (see the module docs).
    fn made_by_run(&self, path: &RelativePathBuf, owners: &[Owner<'_>]) -> bool {
        let held = || owners.iter().flat_map(|owner| owner.before.held(path));
        if held().any(|held| held.was == Was::Gone) {
            return true;
        }
        if self.renamed {
            return self.in_new_folder;
        }
        self.created_in_run
            || held().any(|held| {
                held.was == Was::AsRecorded
                    && held.id.is_some()
                    && self.id.is_some()
                    && held.id != self.id
            })
    }
}

/// A finished run's candidates, and the known state it read without
/// writing, as the tree shows them once the run is done.
#[derive(Debug, Clone)]
pub struct Run<'a> {
    /// The files that are there, and that the run both read and wrote.
    pub candidates: BTreeMap<RelativePathBuf, Candidate>,
    /// The paths that a record of the task lists as a state entry, that the
    /// run read without writing, and that are there.
    pub read_only: BTreeSet<RelativePathBuf>,
    /// The files the run wrote that its archive takes.
    pub outputs: &'a FxHashSet<RelativePathBuf>,
}

impl<'a> Run<'a> {
    /// Look at what the run that tracking recorded as `tracked` left in the
    /// tree of `now`, next to the records of `owners`.
    pub fn look(tracked: &Tracked<'a>, owners: &[Owner<'_>], now: &mut Now<'_>) -> Self {
        let renamed: FxHashSet<&str> =
            tracked.rename_targets.iter().map(|path| path.as_str()).collect();
        // Whether each folder was created after the reference time.
        let mut new_folders: FxHashMap<&str, bool> = FxHashMap::default();
        let mut candidates = BTreeMap::new();
        for path in tracked.read_written {
            if now.stamp(path).is_none() {
                continue;
            }
            let root = now.root();
            let renamed = renamed.contains(path.as_str())
                || folders_above(path).any(|folder| renamed.contains(folder.as_str()));
            let (created_in_run, in_new_folder) = match tracked.reference {
                None => (false, false),
                Some(reference) if renamed => {
                    let is_new = folders_above(path).any(|folder| {
                        *new_folders
                            .entry(folder.as_str())
                            .or_insert_with(|| reference.precedes(&root.join(folder.as_str())))
                    });
                    (false, is_new)
                }
                Some(reference) => (reference.precedes(&root.join(path.as_str())), false),
            };
            let candidate = Candidate { created_in_run, renamed, in_new_folder, id: now.id(path) };
            candidates.insert(path.clone(), candidate);
        }
        let read_only = owners
            .iter()
            .flat_map(|owner| owner.before.state.keys())
            .filter(|path| (tracked.read_only)(path) && now.stamp(path).is_some())
            .cloned()
            .collect();
        Self { candidates, read_only, outputs: tracked.outputs }
    }
}

/// The folders above `path` inside the workspace, the nearest first. The
/// workspace root isn't one of them.
fn folders_above(path: &RelativePath) -> impl Iterator<Item = &RelativePath> {
    iter::successors(path.parent(), |folder| folder.parent())
        .take_while(|folder| !folder.as_str().is_empty())
}

/// How the candidates of a run divide, and what that makes of its result.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Classified {
    /// The candidates the run made: plain outputs.
    pub made: BTreeSet<RelativePathBuf>,
    /// The run's state files: its other candidates, and `read_only`.
    pub state: BTreeSet<RelativePathBuf>,
    /// The known state that the run read without writing. The archive of a
    /// whole result takes these files too.
    pub read_only: BTreeSet<RelativePathBuf>,
    /// The state files that no owner vouches for. A result with one is
    /// bound, unless the task's `output` globs cover the run's outputs.
    pub unvouched: BTreeSet<RelativePathBuf>,
    /// Whether the result is whole. Otherwise it is bound to its tree.
    pub whole: bool,
}

/// Classify `run` next to the records of `owners`, the configurations of
/// its task: which candidates the run made, which files carried state into
/// it, and whether its result is whole (see the module docs). `declared`
/// are the positive globs of the task's `output` config, if it has any.
#[must_use]
pub fn classify(
    run: &Run<'_>,
    owners: &[Owner<'_>],
    declared: Option<&PathGlobSet<'_>>,
) -> Classified {
    let mut made = BTreeSet::new();
    let mut state = run.read_only.clone();
    for (path, candidate) in &run.candidates {
        if candidate.made_by_run(path, owners) {
            made.insert(path.clone());
        } else {
            state.insert(path.clone());
        }
    }
    let covers_outputs = declared.is_some_and(|globs| {
        let covered =
            |path: &RelativePathBuf| state.contains(path) || globs.is_match(path.as_str());
        let own = owners.iter().find(|owner| owner.own);
        run.outputs.iter().all(covered)
            && own.is_none_or(|own| own.before.files.keys().all(covered))
    });
    let unvouched: BTreeSet<RelativePathBuf> = state
        .iter()
        .filter(|path| !owners.iter().any(|owner| owner.vouches_for(path)))
        .cloned()
        .collect();
    let whole = covers_outputs || unvouched.is_empty();
    Classified { made, state, read_only: run.read_only.clone(), unvouched, whole }
}

/// A state file of a result.
#[derive(Debug, Clone, Copy, PartialEq, Eq, SchemaWrite, SchemaRead, Serialize)]
pub struct StateFile {
    /// The hash of its content after the run, computed as an input file's
    /// is. `None` for a file that couldn't be read: nothing then matches it.
    pub hash: Option<u64>,
    /// Whether the result's archive holds the file.
    pub archived: bool,
}

/// What a lookup finds at the path of a state file.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum InTree {
    /// Nothing.
    Missing,
    /// A file with this content hash.
    File(u64),
    /// A folder, or a file that can't be read.
    Other,
}

/// The first `limit` of the state files `state` of a result that keep a
/// lookup from taking it, in path order, each as the change of a file.
/// `in_tree` tells what is at a path now.
///
/// A bound result needs each of them there with the recorded content. A
/// whole result needs each one that its archive lacks either there with the
/// recorded content or missing: a hit puts the archived ones in place.
pub fn state_changes(
    state: &BTreeMap<RelativePathBuf, StateFile>,
    bound: bool,
    mut in_tree: impl FnMut(&RelativePathBuf) -> InTree,
    limit: usize,
) -> Vec<Change> {
    state
        .iter()
        .filter_map(|(path, file)| {
            if !bound && file.archived {
                return None;
            }
            let kind = match in_tree(path) {
                InTree::File(hash) if file.hash == Some(hash) => return None,
                InTree::Missing if !bound => return None,
                InTree::Missing => InputChangeKind::Removed,
                InTree::File(_) | InTree::Other => InputChangeKind::ContentModified,
            };
            Some(Change::File { kind, path: path.clone() })
        })
        .take(limit)
        .collect()
}

/// The first file that keeps a lookup from taking a result because it holds
/// state the result doesn't cover. `carried` are the paths that the record
/// of the result's configuration lists as carried state, in order. `exists`
/// tells whether a file is at a path now, and `covers` whether the result
/// accounts for a path: as one of its state files, a file of its archive,
/// one of its inputs, or a file its run left in place.
pub fn uncovered<'a>(
    carried: impl IntoIterator<Item = &'a RelativePathBuf>,
    mut exists: impl FnMut(&RelativePathBuf) -> bool,
    covers: impl Fn(&RelativePathBuf) -> bool,
) -> Option<&'a RelativePathBuf> {
    carried.into_iter().find(|path| exists(path) && !covers(path))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn rel(path: &str) -> RelativePathBuf {
        RelativePathBuf::new(path).unwrap()
    }

    fn set(paths: &[&str]) -> FxHashSet<RelativePathBuf> {
        paths.iter().copied().map(rel).collect()
    }

    fn sorted(paths: &BTreeSet<RelativePathBuf>) -> Vec<&str> {
        paths.iter().map(|path| path.as_str()).collect()
    }

    /// An id that stands for the `n`th file a test makes.
    #[expect(clippy::unnecessary_wraps, reason = "a record holds an id as an `Option`")]
    fn id(n: u8) -> Option<FileId> {
        let bytes = wincode::serialize(&(0_u64, u64::from(n))).unwrap();
        Some(wincode::deserialize(&bytes).unwrap())
    }

    fn held(was: Was, id: Option<FileId>) -> Held {
        Held { was, id }
    }

    /// A record that was whole, with the owned files and the state entries
    /// `files` and `state`.
    fn record(files: &[(&str, Held)], state: &[(&str, Held)]) -> Before {
        let entries = |entries: &[(&str, Held)]| {
            entries.iter().map(|(path, held)| (rel(path), *held)).collect()
        };
        Before { whole: true, files: entries(files), state: entries(state) }
    }

    const fn own(before: &Before) -> Owner<'_> {
        Owner { own: true, before, left_intact: false }
    }

    const fn sibling(before: &Before, left_intact: bool) -> Owner<'_> {
        Owner { own: false, before, left_intact }
    }

    /// A run with the candidates `candidates`, that wrote `outputs` and
    /// read no known state without writing it.
    fn run<'a>(
        candidates: &[(&str, Candidate)],
        outputs: &'a FxHashSet<RelativePathBuf>,
    ) -> Run<'a> {
        Run {
            candidates: candidates.iter().map(|(path, facts)| (rel(path), *facts)).collect(),
            read_only: BTreeSet::new(),
            outputs,
        }
    }

    const CREATED: Candidate =
        Candidate { created_in_run: true, renamed: false, in_new_folder: false, id: None };
    const OLD: Candidate =
        Candidate { created_in_run: false, renamed: false, in_new_folder: false, id: None };

    /// A file with a creation time after the reference time is one the run
    /// made, unless the run renamed something to it: the renamed file may
    /// be a temporary one that replaced what was there.
    #[test]
    fn a_file_created_during_the_run_is_made_by_it() {
        let outputs = set(&[]);
        let renamed = Candidate { renamed: true, ..CREATED };
        let run =
            run(&[("made.json", CREATED), ("old.json", OLD), ("moved.json", renamed)], &outputs);

        let classified = classify(&run, &[], None);
        assert_eq!(sorted(&classified.made), ["made.json"]);
        assert_eq!(sorted(&classified.state), ["moved.json", "old.json"]);
        assert!(!classified.whole);
    }

    /// Windows hands a file that is removed and made again within seconds
    /// the creation time of the old one. Its id still differs from the one
    /// a record has, which shows the run made it, if the file was as
    /// recorded when the run started.
    #[test]
    fn a_file_with_another_id_than_recorded_is_made_by_the_run() {
        let outputs = set(&[]);
        let replaced = Candidate { id: id(2), ..OLD };
        let candidates = [
            ("owned.js", replaced),
            ("state.js", replaced),
            ("same.js", Candidate { id: id(1), ..OLD }),
            ("changed.js", replaced),
            ("no-id.js", replaced),
            ("unknown.js", replaced),
            ("unreadable.js", OLD),
            ("moved.js", Candidate { renamed: true, ..replaced }),
        ];
        let run = run(&candidates, &outputs);
        let as_recorded = held(Was::AsRecorded, id(1));
        let before = record(
            &[("owned.js", as_recorded), ("moved.js", as_recorded)],
            &[
                ("state.js", as_recorded),
                ("same.js", as_recorded),
                ("changed.js", held(Was::Changed, id(1))),
                ("no-id.js", held(Was::AsRecorded, None)),
                ("unreadable.js", as_recorded),
            ],
        );

        // A sibling's record tells as much as the configuration's own.
        for owner in [own(&before), sibling(&before, false)] {
            let classified = classify(&run, &[owner], None);
            assert_eq!(sorted(&classified.made), ["owned.js", "state.js"]);
            assert_eq!(
                sorted(&classified.state),
                ["changed.js", "moved.js", "no-id.js", "same.js", "unknown.js", "unreadable.js"]
            );
        }
    }

    /// A path that a record held and that had nothing at it when the run
    /// started carried nothing into the run, renamed into place or not.
    #[test]
    fn a_file_at_a_path_that_was_empty_before_the_run_is_made_by_it() {
        let outputs = set(&[]);
        let moved = Candidate { renamed: true, ..OLD };
        let run = run(&[("gone.js", OLD), ("moved.js", moved), ("there.js", OLD)], &outputs);
        let gone = held(Was::Gone, None);
        let before = record(&[("gone.js", gone)], &[("moved.js", gone)]);

        let classified = classify(&run, &[sibling(&before, false)], None);
        assert_eq!(sorted(&classified.made), ["gone.js", "moved.js"]);
        assert_eq!(sorted(&classified.state), ["there.js"]);
    }

    /// A file that the run renamed into place is made by it when a folder
    /// above it is new: nothing was at the path before.
    #[test]
    fn a_renamed_file_in_a_new_folder_is_made_by_the_run() {
        let outputs = set(&[]);
        let in_new = Candidate { renamed: true, in_new_folder: true, ..OLD };
        let in_old = Candidate { renamed: true, in_new_folder: false, ..CREATED };
        let run = run(&[("deps/new/meta.json", in_new), ("deps/meta.json", in_old)], &outputs);

        let classified = classify(&run, &[], None);
        assert_eq!(sorted(&classified.made), ["deps/new/meta.json"]);
        assert_eq!(sorted(&classified.state), ["deps/meta.json"]);
    }

    /// A run without state files has a whole result.
    #[test]
    fn a_run_without_state_is_whole() {
        let outputs = set(&["dist/a.js"]);
        let classified = classify(&run(&[("tsconfig.tsbuildinfo", CREATED)], &outputs), &[], None);
        assert!(classified.whole);
        assert!(classified.state.is_empty());
        assert!(classify(&run(&[], &outputs), &[], None).whole);
    }

    /// Known state that the run read without writing it is a state file
    /// though it is no candidate.
    #[test]
    fn known_state_read_without_a_write_is_a_state_file() {
        let outputs = set(&[]);
        let mut run = run(&[], &outputs);
        run.read_only.insert(rel("tsconfig.tsbuildinfo"));

        let classified = classify(&run, &[], None);
        assert_eq!(sorted(&classified.state), ["tsconfig.tsbuildinfo"]);
        assert_eq!(sorted(&classified.read_only), ["tsconfig.tsbuildinfo"]);
        assert_eq!(sorted(&classified.unvouched), ["tsconfig.tsbuildinfo"]);
        assert!(!classified.whole);

        // The record that lists it vouches for it.
        let before = record(&[], &[("tsconfig.tsbuildinfo", held(Was::AsRecorded, None))]);
        assert!(classify(&run, &[own(&before)], None).whole);
    }

    /// The run's own configuration owns a state file when its record held
    /// the file as recorded, was whole, and had every owned file as recorded
    /// before the run.
    #[test]
    fn the_chain_holds_through_the_configurations_own_record() {
        let outputs = set(&["dist/b.js", "tsconfig.tsbuildinfo"]);
        let run = run(&[("tsconfig.tsbuildinfo", OLD)], &outputs);
        let intact = held(Was::AsRecorded, None);
        let info = ("tsconfig.tsbuildinfo", intact);
        let files = [("dist/a.js", intact), ("dist/b.js", intact)];

        let before = record(&files, &[info]);
        assert!(classify(&run, &[own(&before)], None).whole);
        // The record may own the file in place of listing it as state, as
        // after a hit that restored it.
        let before = record(&[files[0], files[1], info], &[]);
        assert!(classify(&run, &[own(&before)], None).whole);

        // The record wasn't whole.
        let before = Before { whole: false, ..record(&files, &[info]) };
        assert!(!classify(&run, &[own(&before)], None).whole);
        // An owned file changed before the run: the tool may have skipped
        // it, and the archive doesn't take it.
        let before = record(&[files[0], ("dist/b.js", held(Was::Changed, None))], &[info]);
        assert!(!classify(&run, &[own(&before)], None).whole);
        // The state file itself changed before the run.
        let changed = ("tsconfig.tsbuildinfo", held(Was::Changed, None));
        assert!(!classify(&run, &[own(&before_with(&files, changed))], None).whole);
        // No record lists the file.
        assert!(!classify(&run, &[own(&record(&files, &[]))], None).whole);
        assert!(!classify(&run, &[], None).whole);
    }

    fn before_with(files: &[(&str, Held)], state: (&str, Held)) -> Before {
        record(files, &[state])
    }

    /// A sibling owns a state file under the same terms, if the run left
    /// none of the sibling's files as it was: the archive takes no file of
    /// a sibling.
    #[test]
    fn the_chain_holds_through_a_sibling_whose_files_the_run_replaced() {
        let outputs = set(&["dist/a.js", "tsconfig.tsbuildinfo"]);
        let run = run(&[("tsconfig.tsbuildinfo", OLD)], &outputs);
        let intact = held(Was::AsRecorded, None);
        let before = record(&[("dist/a.js", intact)], &[("tsconfig.tsbuildinfo", intact)]);

        assert!(classify(&run, &[sibling(&before, false)], None).whole);
        assert!(!classify(&run, &[sibling(&before, true)], None).whole);
        // One owner is enough.
        let stale = record(&[], &[("tsconfig.tsbuildinfo", held(Was::Changed, None))]);
        assert!(classify(&run, &[own(&stale), sibling(&before, false)], None).whole);
        // Each state file needs one, and the result names those without.
        let mut two = run.clone();
        two.candidates.insert(rel(".eslintcache"), OLD);
        let classified = classify(&two, &[sibling(&before, false)], None);
        assert!(!classified.whole);
        assert_eq!(sorted(&classified.unvouched), [".eslintcache"]);
    }

    /// Positive output globs that match every output the run wrote and every
    /// file its configuration owned make the result whole: the archive
    /// holds every file they match.
    #[test]
    fn declared_outputs_make_a_result_whole() {
        let globs = [vt_str::Str::from("dist/**")];
        let globs = PathGlobSet::new(&globs).unwrap();
        let candidates = [("tsconfig.tsbuildinfo", OLD)];
        let outputs = set(&["dist/b.js", "tsconfig.tsbuildinfo"]);
        let run = run(&candidates, &outputs);

        assert!(classify(&run, &[], Some(&globs)).whole);
        assert!(!classify(&run, &[], None).whole);
        // The state file is still one.
        assert_eq!(sorted(&classify(&run, &[], Some(&globs)).state), ["tsconfig.tsbuildinfo"]);

        // The run wrote an output that no glob matches.
        let outside = set(&["dist/b.js", "types/b.d.ts", "tsconfig.tsbuildinfo"]);
        assert!(!classify(&self::run(&candidates, &outside), &[], Some(&globs)).whole);
        // The configuration owned one before the run.
        let owned = record(&[("types/a.d.ts", held(Was::Changed, None))], &[]);
        assert!(!classify(&run, &[own(&owned)], Some(&globs)).whole);
        // A sibling's files are its own business.
        assert!(classify(&run, &[sibling(&owned, true)], Some(&globs)).whole);
    }

    fn state(files: &[(&str, Option<u64>, bool)]) -> BTreeMap<RelativePathBuf, StateFile> {
        files
            .iter()
            .map(|(path, hash, archived)| {
                (rel(path), StateFile { hash: *hash, archived: *archived })
            })
            .collect()
    }

    fn changes(
        state: &BTreeMap<RelativePathBuf, StateFile>,
        bound: bool,
        tree: &[(&str, InTree)],
    ) -> Vec<(Str, InputChangeKind)> {
        let in_tree = |path: &RelativePathBuf| {
            tree.iter()
                .find(|(at, _)| *at == path.as_str())
                .map_or(InTree::Missing, |(_, found)| *found)
        };
        state_changes(state, bound, in_tree, usize::MAX)
            .into_iter()
            .map(|change| match change {
                Change::File { kind, path } => (Str::from(path.as_str()), kind),
                other => panic!("{other:?}"),
            })
            .collect()
    }

    use vt_str::Str;

    /// A bound result is taken only where each state file is there with the
    /// recorded content, in its archive or not.
    #[test]
    fn a_bound_result_needs_each_state_file_as_its_run_left_it() {
        let state = state(&[
            ("a.info", Some(1), true),
            ("b.info", Some(2), false),
            ("c.info", Some(3), true),
            ("d.info", None, true),
            ("e.info", Some(5), true),
        ]);
        let tree = [
            ("a.info", InTree::File(1)),
            ("b.info", InTree::File(20)),
            ("d.info", InTree::File(4)),
            ("e.info", InTree::Other),
        ];
        assert_eq!(
            changes(&state, true, &tree),
            [
                (Str::from("b.info"), InputChangeKind::ContentModified),
                (Str::from("c.info"), InputChangeKind::Removed),
                (Str::from("d.info"), InputChangeKind::ContentModified),
                (Str::from("e.info"), InputChangeKind::ContentModified),
            ]
        );
        let as_left = [("a.info", InTree::File(1)), ("b.info", InTree::File(2))];
        assert!(
            changes(
                &self::state(&[("a.info", Some(1), true), ("b.info", Some(2), false)]),
                true,
                &as_left
            )
            .is_empty()
        );
        let limited = state_changes(&state, true, |_| InTree::Missing, 1);
        assert_eq!(limited.len(), 1);
    }

    /// A whole result puts the state files of its archive in place. Each
    /// other one must be as the run left it, or missing.
    #[test]
    fn a_whole_result_needs_the_state_files_its_archive_lacks_as_left_or_missing() {
        let state = state(&[
            ("archived.info", Some(1), true),
            ("same.info", Some(2), false),
            ("missing.info", Some(3), false),
            ("other.info", Some(4), false),
            ("folder.info", Some(5), false),
        ]);
        let tree = [
            ("archived.info", InTree::File(10)),
            ("same.info", InTree::File(2)),
            ("other.info", InTree::File(40)),
            ("folder.info", InTree::Other),
        ];
        assert_eq!(
            changes(&state, false, &tree),
            [
                (Str::from("folder.info"), InputChangeKind::ContentModified),
                (Str::from("other.info"), InputChangeKind::ContentModified),
            ]
        );
    }

    /// A result is refused next to a file that the record lists as carried
    /// state, that is there, and that the result doesn't account for.
    #[test]
    fn a_result_must_cover_the_carried_state_that_is_in_the_tree() {
        let carried = [rel("a.info"), rel("b.info"), rel("c.info")];
        let exists = |path: &RelativePathBuf| path.as_str() != "a.info";
        let covers = |path: &RelativePathBuf| path.as_str() == "b.info";
        assert_eq!(uncovered(&carried, exists, covers), Some(&rel("c.info")));
        assert_eq!(uncovered(&carried, exists, |_| true), None);
        assert_eq!(uncovered(&carried, |_| false, |_| false), None);
        assert_eq!(uncovered(&[], |_| true, |_| false), None);
    }
}
