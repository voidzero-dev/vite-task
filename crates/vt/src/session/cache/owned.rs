//! The files that runs and hits put into a worktree, so a hit can remove the
//! ones its result doesn't have, and a run's archive can hold the ones the
//! run left as they were.
//!
//! A hit unpacks its result's archive over the tree. A file that an earlier
//! run or hit left there, and that the result lacks, would stay: after states
//! A, B and A again, the tree would hold B's outputs next to A's, which a run
//! on A may not leave. An incremental tool rewrites only the outputs whose
//! sources changed, and its result depends on the others too. So the local
//! store keeps the files that runs and hits put into each worktree, each with
//! its [`Stamp`]. A hit first removes the recorded files that its archive
//! lacks, and a run's archive holds the recorded files that the run left as
//! they were.
//!
//! # Configurations
//!
//! The store keeps the files by configuration: the executions with one weak
//! fingerprint (command, args, cwd, declared envs, `input` and `output`
//! config) whose tools got the same values for the envs they asked for. The
//! cache shares results the same way, so an archive is made from the files
//! of the runs and hits that its result can stand for:
//!
//! - Two tasks with the same command are one configuration. A run of one
//!   carries the outputs that a run of the other wrote, and a hit of its
//!   result keeps them in either task.
//! - A task whose command, declared env or `output` config changes becomes
//!   another configuration. No file moves from one configuration to another,
//!   so a target's archive holds that target's outputs alone, and the
//!   archive of a changed command holds nothing the old command wrote.
//!
//! The configurations that ran or hit under one task in a worktree are
//! siblings. The store links a task to each of them.
//!
//! # What a configuration owns
//!
//! A configuration owns the files its own runs and hits put there, each
//! while it is as they left it:
//!
//! - After a run, whatever its exit status: the files the run wrote, and the
//!   files the configuration owned before that are unchanged on disk, that
//!   its `output` config takes, and that the run's tools didn't report as
//!   ignored outputs. The files a run wrote are the ones its output globs
//!   match that are new or changed since the task started, and its tracked
//!   writes, except a file the task also read and that the configuration
//!   didn't own: that may be a source file it edits in place, as a formatter
//!   does.
//! - After a hit: the files its archive holds, as the hit restored them, and
//!   the files it owned before that its result names as left in place (see
//!   below).
//!
//! # Files that were there before a hit
//!
//! A hit overwrites a file that is already at a path of its archive. The
//! file is the cache's if the configuration or a sibling owns a file at that
//! path that a run wrote or a hit made. Otherwise it may be someone else's:
//! a hand-made file that an output glob matched, or an output from before
//! the store knew the worktree, as in a tree copied with its `dist`. The
//! record keeps such a file as found:
//!
//! - A run that leaves it unchanged carries it into its archive like any
//!   other file of the record, so the result of an incremental run in a
//!   copied tree holds the outputs the run skipped.
//! - No hit removes it.
//! - A successful run that writes it makes it the cache's.
//!
//! An output that no run wrote and no hit restored stays unknown.
//!
//! # The files of a failed run
//!
//! A file keeps whether a failed run wrote it, until a successful run writes
//! it again, or it changes or goes. Such a file may be junk of the failed
//! run, or an output that an incremental compiler wrote before it reported
//! an error and skips from then on. The cache can't tell the two apart, so a
//! result neither holds such a file nor gets restored where the file is
//! missing:
//!
//! - The archive of a successful run holds the files its configuration owns
//!   once the run is done, without the ones a failed run wrote. A tool that
//!   cleans its output folder removes its old files itself, so they are gone
//!   when the archive is made and the archive lacks them.
//! - The run's result names the files of a failed run that the run left
//!   where they were and that its archive lacks, each with its content
//!   hash. A lookup takes the result only where each of them is there with
//!   that content. Elsewhere the task runs.
//! - A hit leaves those files alone. Checking a file gives the
//!   configuration no claim to it, so the hit adds none of them to the
//!   record. A file that the configuration owned before the hit, and that is
//!   still as recorded, keeps its entry, so the result of the next
//!   successful run there names it again.
//!
//! # What a hit removes
//!
//! Before it unpacks, a hit removes the files that its archive lacks among:
//!
//! - the files its configuration owns, a failed run's too, and
//! - the files a sibling owns directly in a folder that the run of the
//!   hit's result cleaned.
//!
//! A result records what its run did to the files of its siblings. Before a
//! run starts, the cache notes the siblings' files that are as recorded (see
//! [`OwnedOutputs::intact`]). When the run is done, each folder that
//! directly held some of them tells one of three things (see
//! [`seen_in_folders`]):
//!
//! - The run removed at least one and left none as it was: it cleaned the
//!   folder, as a build tool empties the one output folder all its modes
//!   write to.
//! - The run left at least one as it was: it spared the folder, whatever
//!   else it removed there, as a tool that writes next to another target's
//!   files, or that removes one stale file by name.
//! - The run wrote them all again: nothing. Two targets that write side by
//!   side may both write one common file.
//!
//! The result keeps the first two, by folder. Whether a tool cleans a
//! folder can depend on its inputs, such as a config file, so what one run
//! did holds for the result of that run and for no other result of the
//! configuration. A hit removes its siblings' files from the folders its
//! result marks as cleaned, and leaves them in every other folder. What a
//! run did in a folder says nothing about the folders below it.
//!
//! A hit never removes a file that changed since its configuration left it,
//! a file that was there before a hit restored it, a file its result names
//! as an input or as left in place, a file the `output` config doesn't
//! take, or a file outside the workspace.
//!
//! # A sibling's file that a result says nothing about
//!
//! The run of a result may have started in an empty tree. Its result then
//! doesn't tell whether a run in that state removes a sibling's file from a
//! folder it writes to. A lookup refuses a result whose archive holds a file
//! directly in a folder where a sibling owns a file that the archive lacks
//! and that the result has no record of (see [`unknown_folder`]). The task
//! runs next to the sibling's file instead, and its result, stored under the
//! same key, records what the run did in the folder. A sibling's file in a
//! folder that the archive puts no file into stays, as a run would leave it.

use std::{
    collections::{BTreeMap, BTreeSet},
    io, iter,
    time::UNIX_EPOCH,
};

use anyhow::Context as _;
use rustc_hash::{FxHashMap, FxHashSet};
use serde::Serialize;
use vt_glob::path::{PathGlobError, PathGlobSet};
use vt_graph::config::ResolvedGlobConfig;
use vt_path::{AbsolutePath, RelativePath, RelativePathBuf};
use wincode::{SchemaRead, SchemaWrite};

use super::{deserialize_cache, serialize_cache};

/// A file's size and modification time, read without following a link.
#[derive(Debug, Clone, Copy, PartialEq, Eq, SchemaWrite, SchemaRead)]
pub struct Stamp {
    size: u64,
    /// Whole seconds since the Unix epoch.
    secs: i64,
    nanos: u32,
}

impl Stamp {
    /// The stamp of the file or link at `path`. `None` if nothing is there,
    /// if a folder is, or if the file system doesn't say when it changed.
    #[must_use]
    pub fn of(path: &AbsolutePath) -> Option<Self> {
        let metadata = std::fs::symlink_metadata(path.as_path()).ok()?;
        if metadata.is_dir() {
            return None;
        }
        let (secs, nanos) = match metadata.modified().ok()?.duration_since(UNIX_EPOCH) {
            Ok(since) => (i64::try_from(since.as_secs()).ok()?, since.subsec_nanos()),
            // Before the epoch: any encoding does, as long as it differs
            // from every time after it.
            Err(before) => {
                let before = before.duration();
                (-1 - i64::try_from(before.as_secs()).ok()?, before.subsec_nanos())
            }
        };
        Some(Self { size: metadata.len(), secs, nanos })
    }
}

/// Stamps by workspace-relative path.
pub type Stamps = FxHashMap<RelativePathBuf, Stamp>;

/// The stamps of the files and links among `paths` under `root`.
#[must_use]
pub fn stamps(root: &AbsolutePath, paths: &[RelativePathBuf]) -> Stamps {
    paths
        .iter()
        .filter_map(|path| Some((path.clone(), Stamp::of(&root.join(path.as_str()))?)))
        .collect()
}

/// The paths a task's `output` config takes as outputs.
#[derive(Debug)]
pub struct OutputFilter<'a> {
    /// `None` with inference on: every file the task writes is an output.
    positive: Option<PathGlobSet<'a>>,
    negative: PathGlobSet<'a>,
}

impl<'a> OutputFilter<'a> {
    /// # Errors
    ///
    /// Returns an error if a glob of `config` is invalid.
    pub fn new(config: &'a ResolvedGlobConfig) -> Result<Self, PathGlobError> {
        let positive = if config.includes_auto {
            None
        } else {
            Some(PathGlobSet::new(&config.positive_globs)?)
        };
        Ok(Self { positive, negative: PathGlobSet::new(&config.negative_globs)? })
    }

    fn takes(&self, path: &RelativePathBuf) -> bool {
        self.positive.as_ref().is_none_or(|globs| globs.is_match(path.as_str()))
            && !self.negative.is_match(path.as_str())
    }
}

/// What a finished run tells about the files it wrote.
#[derive(Debug, Default, Clone, Copy)]
pub struct FinishedRun<'a> {
    /// For a task with output globs: the stamps of the files they matched
    /// before the task started, and the files they match now.
    pub globbed: Option<(&'a Stamps, &'a [RelativePathBuf])>,
    /// For a task with inferred outputs: the tracked writes its archive
    /// takes, and those among them that the task also read.
    pub tracked: Option<(&'a FxHashSet<RelativePathBuf>, &'a FxHashSet<RelativePathBuf>)>,
    /// The paths the run's tools reported as ignored outputs: each names a
    /// file, or a folder with everything under it.
    pub ignored_outputs: Option<&'a FxHashSet<RelativePathBuf>>,
    /// Whether the run failed.
    pub failed: bool,
}

impl FinishedRun<'_> {
    fn ignores(&self, path: &RelativePathBuf) -> bool {
        self.ignored_outputs
            .is_some_and(|ignored| ignored.iter().any(|ignored| is_in_or_below(path, ignored)))
    }
}

/// Whether `path` is `folder` or something under it. The empty folder is the
/// workspace root.
fn is_in_or_below(path: &RelativePath, folder: &RelativePath) -> bool {
    path.strip_prefix(folder).is_some()
}

/// How a file came into a configuration's record.
#[derive(Debug, Clone, Copy, PartialEq, Eq, SchemaWrite, SchemaRead)]
enum Mark {
    /// A successful run wrote the file, or a hit made it.
    Made,
    /// A failed run wrote the file.
    Failed,
    /// The file was there when a hit restored it, at a path where no
    /// configuration of the task owned a file of the other two kinds. It
    /// may be someone else's, so no hit removes it.
    Found,
}

/// A file a configuration owns.
#[derive(Debug, Clone, Copy, PartialEq, Eq, SchemaWrite, SchemaRead)]
struct Owned {
    /// The file as the configuration left it.
    stamp: Stamp,
    mark: Mark,
}

/// The files that the runs and hits of one configuration put into a worktree,
/// by workspace-relative path, each as they left it.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct OwnedOutputs {
    files: BTreeMap<RelativePathBuf, Owned>,
}

impl OwnedOutputs {
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.files.is_empty()
    }

    /// The paths of the owned files, sorted.
    pub fn paths(&self) -> impl Iterator<Item = &RelativePathBuf> {
        self.files.keys()
    }

    /// The owned files that the archive of a successful run's result takes,
    /// sorted: all but the ones a failed run wrote.
    pub fn archived(&self) -> impl Iterator<Item = &RelativePathBuf> {
        self.files.iter().filter(|(_, owned)| owned.mark != Mark::Failed).map(|(path, _)| path)
    }

    /// The owned files that a failed run wrote, sorted. After a successful
    /// run they are the ones the run left where they were: its result names
    /// those its archive lacks.
    pub fn left_in_place(&self) -> impl Iterator<Item = &RelativePathBuf> {
        self.files.iter().filter(|(_, owned)| owned.mark == Mark::Failed).map(|(path, _)| path)
    }

    /// # Errors
    ///
    /// Returns an error if encoding or compressing fails.
    pub fn encode(&self) -> anyhow::Result<Vec<u8>> {
        Ok(zstd::bulk::compress(&serialize_cache(&self.files)?, 0)?)
    }

    /// # Errors
    ///
    /// Returns an error if `bytes` isn't what [`Self::encode`] made.
    pub fn decode(bytes: &[u8]) -> anyhow::Result<Self> {
        Ok(Self { files: deserialize_cache(&zstd::decode_all(bytes)?)? })
    }

    /// The owned files that `filter` takes as outputs.
    fn taken<'a>(
        &'a self,
        filter: &'a OutputFilter<'_>,
    ) -> impl Iterator<Item = (&'a RelativePathBuf, &'a Owned)> {
        self.files.iter().filter(|(path, _)| filter.takes(path))
    }

    /// The owned files that are as the configuration left them under `root`.
    /// Taken before a run of a sibling starts, they tell afterwards what the
    /// run did to them (see [`seen_in_folders`]).
    #[must_use]
    pub fn intact(&self, root: &AbsolutePath) -> Self {
        let files = self
            .files
            .iter()
            .filter(|(path, owned)| Stamp::of(&root.join(path.as_str())) == Some(owned.stamp))
            .map(|(path, owned)| (path.clone(), *owned))
            .collect();
        Self { files }
    }

    /// What the configuration owns after a run of it left `run`, whatever
    /// the run's exit status: the files it owned that are unchanged under
    /// `root`, each with its mark, and the files the run wrote, as they are
    /// now and marked with whether the run failed. So a file that a failed
    /// run wrote keeps its mark until a successful run writes it again, and
    /// a file that was there before a hit is the cache's once a run writes
    /// it.
    ///
    /// The archive of a successful run's result holds the files without the
    /// mark (see [`Self::archived`]), and the result names the others (see
    /// [`Self::left_in_place`]).
    #[must_use]
    pub fn after_run(
        &self,
        filter: &OutputFilter<'_>,
        run: &FinishedRun<'_>,
        root: &AbsolutePath,
    ) -> Self {
        let mut now = Now { root, stamps: FxHashMap::default() };
        let mark = if run.failed { Mark::Failed } else { Mark::Made };
        // An output that an incremental tool didn't rewrite still belongs to
        // the configuration.
        let mut files: BTreeMap<RelativePathBuf, Owned> = self
            .taken(filter)
            .filter(|(path, owned)| !run.ignores(path) && now.stamp(path) == Some(owned.stamp))
            .map(|(path, owned)| (path.clone(), *owned))
            .collect();
        if let Some((before, matched)) = run.globbed {
            for path in matched {
                // A file that is as it was before the task started is one
                // the task didn't write, though the glob matches it.
                if let Some(stamp) = now.stamp(path)
                    && before.get(path) != Some(&stamp)
                {
                    files.insert(path.clone(), Owned { stamp, mark });
                }
            }
        }
        if let Some((written, read)) = run.tracked {
            for path in written {
                // A file the task read and wrote may be a source file it
                // edits in place, unless the configuration made it earlier.
                if read.contains(path) && !self.files.contains_key(path) {
                    continue;
                }
                if let Some(stamp) = now.stamp(path) {
                    files.insert(path.clone(), Owned { stamp, mark });
                }
            }
        }
        Self { files }
    }

    /// Start a restore of `result`, a result of the configuration whose
    /// archive holds `archive_files`. Remove the files under `root` that
    /// the archive doesn't hold, that the result names neither as an input
    /// nor as left in place, and that `filter` takes, among the files the
    /// configuration owns and the files its `siblings` own directly in a
    /// folder that the result's run cleaned. Each goes only while it is as
    /// its owner left it, and a file that was there before a hit restored it
    /// stays. Then remove the folders this leaves empty.
    ///
    /// # Errors
    ///
    /// Returns an error if a file can't be removed.
    pub fn begin_restore(
        &self,
        siblings: &[&Self],
        filter: &OutputFilter<'_>,
        archive_files: &[RelativePathBuf],
        result: RestoredResult<'_>,
        root: &AbsolutePath,
    ) -> anyhow::Result<Restoring> {
        let RestoredResult { is_input, left_in_place, folders } = result;
        // Unpacking skips a name that leaves the workspace, and a file out
        // there is never a configuration's, whatever a downloaded result
        // lists.
        let archive_files: Vec<RelativePathBuf> =
            archive_files.iter().filter(|path| stays_inside(path)).cloned().collect();
        // A file that is there, at a path where no configuration of the
        // task owns a file that a run wrote or a hit made, may be someone
        // else's. It stays so though the restore overwrites it.
        let is_the_caches = |path: &RelativePathBuf| {
            iter::once(self)
                .chain(siblings.iter().copied())
                .filter_map(|outputs| outputs.files.get(path))
                .any(|owned| owned.mark != Mark::Found)
        };
        let found = archive_files
            .iter()
            .filter(|path| !is_the_caches(path) && Stamp::of(&root.join(path.as_str())).is_some())
            .cloned()
            .collect();
        let in_archive: FxHashSet<&RelativePathBuf> = archive_files.iter().collect();
        // The lookup found each of these files with the content the result
        // names. The result's run left them where they were, and so does
        // the restore.
        let named: FxHashSet<&RelativePathBuf> = left_in_place
            .keys()
            .filter(|path| stays_inside(path) && filter.takes(path) && !in_archive.contains(path))
            .collect();
        // The result's run removed its siblings' files from the folders it
        // cleaned, and a run tells nothing about the folders below one.
        let cleaned_folders: FxHashSet<&str> = folders
            .iter()
            .filter(|(_, seen)| **seen == Seen::Cleans)
            .map(|(folder, _)| folder.as_str())
            .collect();
        let cleaned =
            siblings.iter().flat_map(|outputs| outputs.taken(filter)).filter(|(path, _)| {
                path.parent().is_some_and(|folder| cleaned_folders.contains(folder.as_str()))
            });
        let stale: BTreeSet<&RelativePathBuf> = self
            .taken(filter)
            .chain(cleaned)
            .filter(|(path, owned)| {
                owned.mark != Mark::Found
                    && !in_archive.contains(path)
                    && !is_input(path)
                    && !named.contains(path)
                    && Stamp::of(&root.join(path.as_str())) == Some(owned.stamp)
            })
            .map(|(path, _)| path)
            .collect();
        remove_files(root, stale)?;
        // The restore only checked the files left in place, which gives the
        // configuration no claim to them. The entries its record holds for
        // them already stay.
        let kept = named
            .into_iter()
            .filter_map(|path| Some((path.clone(), *self.files.get(path)?)))
            .collect();
        Ok(Restoring { archive_files, found, kept })
    }
}

/// What a result says about the files that a hit of it finds in the tree,
/// besides the files its archive holds.
#[derive(Clone, Copy)]
pub struct RestoredResult<'a> {
    /// Whether the result names a path as an input.
    pub is_input: &'a dyn Fn(&RelativePathBuf) -> bool,
    /// The files that the result's run left in place: a failed run wrote
    /// them, and the result names each with its content hash without
    /// holding it.
    pub left_in_place: &'a BTreeMap<RelativePathBuf, u64>,
    /// What the result's run did to the files that its siblings owned
    /// directly in a folder, by folder (see [`seen_in_folders`]). The empty
    /// folder is the workspace root.
    pub folders: &'a BTreeMap<RelativePathBuf, Seen>,
}

/// The folder that keeps a lookup from taking `result`, if one does: a
/// folder that the result's archive puts a file directly into, and where a
/// sibling owns a file that the archive lacks and that the result's run
/// tells nothing about. The run saw no sibling's file there, so nothing
/// shows whether a run in the result's state removes the file or leaves it.
///
/// `siblings` are the files that the result's siblings own and that are as
/// recorded (see [`OwnedOutputs::intact`]). A file that was there before a
/// hit restored it, one that `filter` doesn't take, and one that the result
/// names as an input or as left in place don't count: no hit removes them. A
/// folder that the result marks as cleaned or as spared is settled too.
///
/// `archive_files` lists the files of the result's archive. It is called
/// only if a sibling's file is left to decide on.
#[must_use]
pub fn unknown_folder(
    siblings: &[&OwnedOutputs],
    filter: &OutputFilter<'_>,
    result: RestoredResult<'_>,
    archive_files: impl FnOnce() -> Vec<RelativePathBuf>,
) -> Option<RelativePathBuf> {
    let RestoredResult { is_input, left_in_place, folders } = result;
    let settled: FxHashSet<&str> = folders.keys().map(|folder| folder.as_str()).collect();
    let unknown: BTreeSet<&RelativePathBuf> = siblings
        .iter()
        .flat_map(|outputs| outputs.taken(filter))
        .filter(|(path, owned)| {
            owned.mark != Mark::Found
                && !is_input(path)
                && !left_in_place.contains_key(*path)
                && path.parent().is_some_and(|folder| !settled.contains(folder.as_str()))
        })
        .map(|(path, _)| path)
        .collect();
    if unknown.is_empty() {
        return None;
    }
    let archive_files = archive_files();
    let in_archive: FxHashSet<&RelativePathBuf> = archive_files.iter().collect();
    let written: FxHashSet<&str> =
        archive_files.iter().filter_map(|path| path.parent()).map(RelativePath::as_str).collect();
    unknown
        .into_iter()
        .filter(|path| !in_archive.contains(path))
        .filter_map(|path| path.parent())
        .find(|folder| written.contains(folder.as_str()))
        .map(RelativePath::to_relative_path_buf)
}

/// What a run did to the files that its siblings owned directly in a
/// folder.
#[derive(Debug, Clone, Copy, PartialEq, Eq, SchemaWrite, SchemaRead, Serialize)]
pub enum Seen {
    /// It removed at least one of them and left none as it was.
    Cleans,
    /// It left at least one of them as it was.
    Spares,
}

/// What a finished run was seen to do in each folder under `root` that
/// directly held a file of `before`. `before` are the files that the run's
/// siblings owned, as recorded, before the run started (see
/// [`OwnedOutputs::intact`]). A folder whose files the run all wrote again
/// tells nothing, and isn't listed.
#[must_use]
pub fn seen_in_folders<'a>(
    root: &AbsolutePath,
    before: impl IntoIterator<Item = &'a OwnedOutputs>,
) -> BTreeMap<RelativePathBuf, Seen> {
    let mut seen = BTreeMap::new();
    for (path, owned) in before.into_iter().flat_map(|outputs| &outputs.files) {
        let Some(folder) = path.parent() else { continue };
        let file = root.join(path.as_str());
        let did = if Stamp::of(&file) == Some(owned.stamp) {
            Seen::Spares
        } else if is_gone(&file) {
            Seen::Cleans
        } else {
            continue;
        };
        let folder = seen.entry(folder.to_relative_path_buf()).or_insert(did);
        // One file left as it was outweighs the removed ones.
        if did == Seen::Spares {
            *folder = did;
        }
    }
    seen
}

/// Whether nothing is at `path`: no file, link or folder.
fn is_gone(path: &AbsolutePath) -> bool {
    std::fs::symlink_metadata(path.as_path()).is_err_and(|err| {
        // A folder above the path that is a file now holds nothing either.
        matches!(err.kind(), io::ErrorKind::NotFound | io::ErrorKind::NotADirectory)
    })
}

/// Whether `path` names something under the root it is relative to.
fn stays_inside(path: &RelativePathBuf) -> bool {
    !path.as_str().split('/').any(|part| part == "..")
}

/// The stamps of the files under `root` as they are now, each read once.
struct Now<'a> {
    root: &'a AbsolutePath,
    stamps: FxHashMap<&'a RelativePathBuf, Option<Stamp>>,
}

impl<'a> Now<'a> {
    fn stamp(&mut self, path: &'a RelativePathBuf) -> Option<Stamp> {
        *self.stamps.entry(path).or_insert_with(|| Stamp::of(&self.root.join(path.as_str())))
    }
}

/// A restore between removing the stale files and recording what it left.
#[derive(Debug)]
pub struct Restoring {
    archive_files: Vec<RelativePathBuf>,
    /// The archive's files that were there before the restore and weren't
    /// the cache's.
    found: FxHashSet<RelativePathBuf>,
    /// The entries that the configuration's record held for the files the
    /// result names as left in place.
    kept: Vec<(RelativePathBuf, Owned)>,
}

impl Restoring {
    /// What the configuration owns once the archive is unpacked under
    /// `root`: the archive's files, as the restore left them, and the files
    /// left in place that it owned before and that are still as recorded,
    /// each with the entry it had.
    #[must_use]
    pub fn finish(self, root: &AbsolutePath) -> OwnedOutputs {
        let Self { archive_files, found, kept } = self;
        let stamp = |path: &RelativePathBuf| Stamp::of(&root.join(path.as_str()));
        let kept = kept.into_iter().filter(|(path, owned)| stamp(path) == Some(owned.stamp));
        let restored = archive_files.into_iter().filter_map(|path| {
            let mark = if found.contains(&path) { Mark::Found } else { Mark::Made };
            let stamp = stamp(&path)?;
            Some((path, Owned { stamp, mark }))
        });
        OwnedOutputs { files: kept.chain(restored).collect() }
    }
}

/// Remove the files and links `paths` under `root`, then the folders above
/// them that this left empty, the deepest first. A path that's already gone
/// is fine, and so is a folder that can't be removed.
fn remove_files<'a>(
    root: &AbsolutePath,
    paths: impl IntoIterator<Item = &'a RelativePathBuf>,
) -> anyhow::Result<()> {
    let mut folders: FxHashSet<RelativePathBuf> = FxHashSet::default();
    for path in paths {
        match remove_file(&root.join(path.as_str())) {
            Err(err) if err.kind() != io::ErrorKind::NotFound => {
                return Err(err)
                    .with_context(|| vt_str::format!("failed to remove the stale output {path}"));
            }
            _ => {}
        }
        let mut folder = path.parent();
        // A folder already reached from another path has its parents too.
        while let Some(parent) = folder
            && !parent.as_str().is_empty()
            && folders.insert(parent.to_relative_path_buf())
        {
            folder = parent.parent();
        }
    }
    let mut folders: Vec<RelativePathBuf> = folders.into_iter().collect();
    // In reverse order a folder comes after what is in it.
    folders.sort_unstable_by(|a, b| b.as_str().cmp(a.as_str()));
    for folder in &folders {
        // Fails for a folder that still holds something, which then stays.
        let _ = std::fs::remove_dir(root.join(folder.as_str()).as_path());
    }
    Ok(())
}

#[cfg(not(windows))]
fn remove_file(path: &AbsolutePath) -> io::Result<()> {
    std::fs::remove_file(path.as_path())
}

/// Windows removes a link to a folder as a folder.
#[cfg(windows)]
fn remove_file(path: &AbsolutePath) -> io::Result<()> {
    use std::os::windows::fs::FileTypeExt as _;

    let metadata = std::fs::symlink_metadata(path.as_path())?;
    if metadata.file_type().is_symlink_dir() {
        std::fs::remove_dir(path.as_path())
    } else {
        std::fs::remove_file(path.as_path())
    }
}

#[cfg(test)]
mod tests {
    use std::{
        fs,
        time::{Duration, SystemTime},
    };

    use tempfile::TempDir;
    use vt_path::AbsolutePathBuf;
    use vt_str::Str;

    use super::{super::archive, *};

    fn workspace() -> (TempDir, AbsolutePathBuf) {
        let tmp = TempDir::new().unwrap();
        let root = AbsolutePathBuf::new(tmp.path().to_path_buf()).unwrap();
        (tmp, root)
    }

    fn rel(path: &str) -> RelativePathBuf {
        RelativePathBuf::new(path).unwrap()
    }

    fn set(paths: &[&str]) -> FxHashSet<RelativePathBuf> {
        paths.iter().copied().map(rel).collect()
    }

    /// Write `content` to `path` under `root`, making its folders, with a
    /// modification time `age` seconds in the past, so two writes of a file
    /// differ in it whatever the clock's resolution.
    fn write(root: &AbsolutePath, path: &str, content: &str, age: u64) {
        let path = root.join(path);
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(&path, content).unwrap();
        let file = fs::File::options().write(true).open(&path).unwrap();
        file.set_modified(SystemTime::now() - Duration::from_secs(age)).unwrap();
    }

    fn config(auto: bool, positive: &[&str], negative: &[&str]) -> ResolvedGlobConfig {
        let globs = |globs: &[&str]| globs.iter().map(|glob| Str::from(*glob)).collect();
        ResolvedGlobConfig {
            includes_auto: auto,
            positive_globs: globs(positive),
            negative_globs: globs(negative),
        }
    }

    /// The files `paths` as they are under `root`, as a configuration owns
    /// them after a successful run wrote them.
    fn owned(root: &AbsolutePath, paths: &[&str]) -> OwnedOutputs {
        let paths: Vec<RelativePathBuf> = paths.iter().copied().map(rel).collect();
        let files = stamps(root, &paths)
            .into_iter()
            .map(|(path, stamp)| (path, Owned { stamp, mark: Mark::Made }))
            .collect();
        OwnedOutputs { files }
    }

    fn names(owned: &OwnedOutputs) -> Vec<&str> {
        owned.files.keys().map(|path| path.as_str()).collect()
    }

    /// The owned files with the mark `mark`.
    fn marked(owned: &OwnedOutputs, mark: Mark) -> Vec<&str> {
        let marked = owned.files.iter().filter(|(_, owned)| owned.mark == mark);
        marked.map(|(path, _)| path.as_str()).collect()
    }

    fn listed(root: &AbsolutePath, dir: &str) -> BTreeSet<Str> {
        fs::read_dir(root.join(dir))
            .unwrap()
            .map(|entry| Str::from(entry.unwrap().file_name().to_str().unwrap()))
            .collect()
    }

    /// A result whose archive holds `archive_files`, that names the path
    /// `input` as an input, that names `left_in_place` as the files its
    /// run left in place, and whose run did `folders` to its siblings'
    /// files.
    struct Result {
        archive_files: Vec<RelativePathBuf>,
        input: Option<RelativePathBuf>,
        left_in_place: BTreeMap<RelativePathBuf, u64>,
        folders: BTreeMap<RelativePathBuf, Seen>,
    }

    impl Result {
        fn of(archive_files: &[&str]) -> Self {
            Self {
                archive_files: archive_files.iter().copied().map(rel).collect(),
                input: None,
                left_in_place: BTreeMap::new(),
                folders: BTreeMap::new(),
            }
        }

        fn with_input(self, input: &str) -> Self {
            Self { input: Some(rel(input)), ..self }
        }

        fn leaving(self, left_in_place: &[&str]) -> Self {
            let left_in_place = left_in_place.iter().map(|path| (rel(path), 0)).collect();
            Self { left_in_place, ..self }
        }

        /// The result of a run that did `seen` in `folder`.
        fn seen(mut self, folder: &str, seen: Seen) -> Self {
            self.folders.insert(rel(folder), seen);
            self
        }

        /// Start a restore of the result, as a hit of a configuration that
        /// owns `previous` does next to `siblings`.
        fn begin(
            &self,
            previous: &OwnedOutputs,
            siblings: &[OwnedOutputs],
            config: &ResolvedGlobConfig,
            root: &AbsolutePath,
        ) -> Restoring {
            let filter = OutputFilter::new(config).unwrap();
            let siblings: Vec<&OwnedOutputs> = siblings.iter().collect();
            let is_input = self.is_input();
            previous
                .begin_restore(&siblings, &filter, &self.archive_files, self.says(&is_input), root)
                .unwrap()
        }

        /// The folder that keeps a lookup from taking the result next to
        /// the files of `siblings` that are as recorded under `root`.
        fn unknown_folder(
            &self,
            siblings: &[OwnedOutputs],
            config: &ResolvedGlobConfig,
            root: &AbsolutePath,
        ) -> Option<RelativePathBuf> {
            let filter = OutputFilter::new(config).unwrap();
            let intact: Vec<OwnedOutputs> =
                siblings.iter().map(|outputs| outputs.intact(root)).collect();
            let intact: Vec<&OwnedOutputs> = intact.iter().collect();
            let is_input = self.is_input();
            unknown_folder(&intact, &filter, self.says(&is_input), || self.archive_files.clone())
        }

        fn is_input(&self) -> impl Fn(&RelativePathBuf) -> bool + '_ {
            |path| self.input.as_ref() == Some(path)
        }

        fn says<'a>(
            &'a self,
            is_input: &'a dyn Fn(&RelativePathBuf) -> bool,
        ) -> RestoredResult<'a> {
            RestoredResult { is_input, left_in_place: &self.left_in_place, folders: &self.folders }
        }
    }

    /// Restore `files`, archived as they are under `from`, into `root`, as a
    /// hit of a configuration that owns `previous` does next to `siblings`.
    /// Returns what the configuration owns then.
    fn restore_next_to(
        previous: &OwnedOutputs,
        siblings: &[OwnedOutputs],
        config: &ResolvedGlobConfig,
        from: &AbsolutePath,
        files: &[&str],
        root: &AbsolutePath,
    ) -> OwnedOutputs {
        let files: Vec<RelativePathBuf> = files.iter().copied().map(rel).collect();
        let archive_path = from.join("outputs.tar.zst");
        archive::create_output_archive(from, &files, &[], &archive_path).unwrap();
        let listed = archive::list_output_files(&archive_path).unwrap();
        let listed: Vec<&str> = listed.iter().map(Str::as_str).collect();
        let restoring = Result::of(&listed).begin(previous, siblings, config, root);
        archive::extract_output_archive(root, &archive_path).unwrap();
        restoring.finish(root)
    }

    /// [`restore_next_to`], for a configuration without siblings.
    fn restore(
        previous: &OwnedOutputs,
        config: &ResolvedGlobConfig,
        from: &AbsolutePath,
        files: &[&str],
        root: &AbsolutePath,
    ) -> OwnedOutputs {
        restore_next_to(previous, &[], config, from, files, root)
    }

    /// A run with output globs, from the files they matched before it.
    fn globbed_run(
        root: &AbsolutePath,
        owned: &OwnedOutputs,
        config: &ResolvedGlobConfig,
        before: &Stamps,
        matched: &[&str],
    ) -> OwnedOutputs {
        let matched: Vec<RelativePathBuf> = matched.iter().copied().map(rel).collect();
        let run = FinishedRun { globbed: Some((before, &matched)), ..FinishedRun::default() };
        owned.after_run(&OutputFilter::new(config).unwrap(), &run, root)
    }

    /// A run with inferred outputs that wrote `written` and read none of
    /// them.
    fn tracked_run(
        root: &AbsolutePath,
        owned: &OwnedOutputs,
        config: &ResolvedGlobConfig,
        written: &[&str],
        failed: bool,
    ) -> OwnedOutputs {
        let (written, read) = (set(written), FxHashSet::default());
        let run =
            FinishedRun { tracked: Some((&written, &read)), failed, ..FinishedRun::default() };
        owned.after_run(&OutputFilter::new(config).unwrap(), &run, root)
    }

    #[test]
    fn a_stamp_is_of_a_file_or_a_link_and_follows_its_size_and_time() {
        let (_tmp, root) = workspace();
        write(&root, "dist/a.txt", "one", 30);
        let first = Stamp::of(&root.join("dist/a.txt")).unwrap();
        assert_eq!(Stamp::of(&root.join("dist/a.txt")), Some(first));
        write(&root, "dist/a.txt", "one", 20);
        let later = Stamp::of(&root.join("dist/a.txt")).unwrap();
        assert_ne!(later, first);
        write(&root, "dist/a.txt", "three", 20);
        assert_ne!(Stamp::of(&root.join("dist/a.txt")), Some(later));
        assert_eq!(Stamp::of(&root.join("dist")), None);
        assert_eq!(Stamp::of(&root.join("dist/missing.txt")), None);
    }

    #[test]
    fn a_run_with_globs_owns_the_matches_it_wrote() {
        let (_tmp, root) = workspace();
        let config = config(false, &["dist/**"], &["dist/skip/**"]);
        write(&root, "dist/kept.txt", "kept", 50);
        write(&root, "dist/rewritten.txt", "old", 50);
        write(&root, "dist/hand.txt", "mine", 50);
        write(&root, "dist/edited.txt", "task", 50);
        write(&root, "dist/skip/x.txt", "x", 50);
        write(&root, "other/y.txt", "y", 50);
        let previous =
            owned(&root, &["dist/kept.txt", "dist/edited.txt", "dist/skip/x.txt", "other/y.txt"]);
        // Someone changes an owned file before the run, which leaves it be.
        write(&root, "dist/edited.txt", "by hand", 40);
        let all = [
            "dist/kept.txt",
            "dist/rewritten.txt",
            "dist/hand.txt",
            "dist/edited.txt",
            "dist/new.txt",
        ];
        let before = stamps(&root, &all.map(rel));
        // The run rewrites one file and makes another.
        write(&root, "dist/rewritten.txt", "new", 10);
        write(&root, "dist/new.txt", "new", 10);

        let next = globbed_run(&root, &previous, &config, &before, &all);
        // `kept.txt` is carried, `rewritten.txt` and `new.txt` were written.
        // `hand.txt` was there and is unchanged, `edited.txt` changed outside
        // the run, and the config excludes `skip/x.txt` and `other/y.txt`.
        assert_eq!(names(&next), ["dist/kept.txt", "dist/new.txt", "dist/rewritten.txt"]);
        assert_eq!(
            next.files[&rel("dist/new.txt")].stamp,
            Stamp::of(&root.join("dist/new.txt")).unwrap()
        );
    }

    #[test]
    fn a_tracked_run_owns_what_it_wrote_and_did_not_read() {
        let (_tmp, root) = workspace();
        let config = config(true, &[], &[]);
        let filter = OutputFilter::new(&config).unwrap();
        write(&root, "out/a.js", "a", 50);
        write(&root, "src/formatted.ts", "x", 50);
        write(&root, "out/cache.json", "{}", 50);
        let previous = owned(&root, &["out/cache.json"]);
        write(&root, "out/cache.json", "{\"n\":1}", 10);
        let written = set(&["out/a.js", "src/formatted.ts", "out/cache.json", "out/gone.js"]);
        let read = set(&["src/formatted.ts", "out/cache.json"]);
        let run = FinishedRun { tracked: Some((&written, &read)), ..FinishedRun::default() };

        let next = previous.after_run(&filter, &run, &root);
        // `formatted.ts` was read and written, and the configuration never
        // owned it. `cache.json` was too, and the configuration made it
        // earlier. `gone.js` isn't there.
        assert_eq!(names(&next), ["out/a.js", "out/cache.json"]);
        assert_eq!(
            next.files[&rel("out/cache.json")].stamp,
            Stamp::of(&root.join("out/cache.json")).unwrap()
        );
    }

    #[test]
    fn a_run_without_what_it_wrote_keeps_the_unchanged_files() {
        let (_tmp, root) = workspace();
        let config = config(true, &[], &["out/skip.js"]);
        let filter = OutputFilter::new(&config).unwrap();
        write(&root, "out/a.js", "a", 50);
        write(&root, "out/b.js", "b", 50);
        write(&root, "out/skip.js", "s", 50);
        let previous = owned(&root, &["out/a.js", "out/b.js", "out/skip.js", "out/gone.js"]);
        write(&root, "out/b.js", "changed", 10);

        let next = previous.after_run(&filter, &FinishedRun::default(), &root);
        assert_eq!(names(&next), ["out/a.js"]);
    }

    /// A tool reports a path as an ignored output once it writes there what
    /// no result should hold. The configuration gives up the files it owned
    /// at that path and under it.
    #[test]
    fn a_run_gives_up_the_files_its_tools_report_as_ignored_outputs() {
        let (_tmp, root) = workspace();
        let config = config(true, &[], &[]);
        let filter = OutputFilter::new(&config).unwrap();
        let files = ["out/a.js", "out/cache/deep/x.bin", "out/cache2/y.bin", "out/log.txt"];
        for path in files {
            write(&root, path, "task", 50);
        }
        let previous = owned(&root, &files);
        let ignored = set(&["out/cache", "out/log.txt"]);
        let run = FinishedRun { ignored_outputs: Some(&ignored), ..FinishedRun::default() };

        let next = previous.after_run(&filter, &run, &root);
        // `out/cache2` only starts like the ignored folder's name.
        assert_eq!(names(&next), ["out/a.js", "out/cache2/y.bin"]);
    }

    /// A run starts from the files its own configuration owns. The files of
    /// another configuration are in the tree as well, and the run leaves
    /// them: they stay the other's.
    #[test]
    fn a_run_carries_the_files_of_its_own_configuration_alone() {
        let (_tmp, root) = workspace();
        let config = config(true, &[], &[]);
        write(&root, "dist/client/index.js", "client", 50);
        let client =
            tracked_run(&root, &OwnedOutputs::default(), &config, &["dist/client/index.js"], false);

        // The server's first run, next to the client's output.
        write(&root, "dist/server/index.js", "server", 40);
        let server =
            tracked_run(&root, &OwnedOutputs::default(), &config, &["dist/server/index.js"], false);
        assert_eq!(names(&server), ["dist/server/index.js"]);

        // A run of each that writes nothing carries its own file.
        assert_eq!(tracked_run(&root, &server, &config, &[], false), server);
        assert_eq!(tracked_run(&root, &client, &config, &[], false), client);
    }

    /// A failed run owns what it wrote, and each file keeps that a failed
    /// run wrote it until a successful run writes it again: the archive of
    /// a successful run's result leaves such a file out, and the result
    /// names it instead.
    #[test]
    fn a_file_of_a_failed_run_keeps_its_mark_until_a_successful_run_writes_it() {
        let (_tmp, root) = workspace();
        let config = config(true, &[], &[]);
        let lists = |owned: &OwnedOutputs| -> (Vec<Str>, Vec<Str>) {
            let names = |paths: &mut dyn Iterator<Item = &RelativePathBuf>| {
                paths.map(|path| Str::from(path.as_str())).collect()
            };
            (names(&mut owned.archived()), names(&mut owned.left_in_place()))
        };
        write(&root, "dist/a.js", "a", 50);
        write(&root, "dist/b.js", "half", 50);
        let failed = tracked_run(
            &root,
            &OwnedOutputs::default(),
            &config,
            &["dist/a.js", "dist/b.js"],
            true,
        );
        assert_eq!(names(&failed), ["dist/a.js", "dist/b.js"]);
        assert_eq!(marked(&failed, Mark::Failed), ["dist/a.js", "dist/b.js"]);

        // A second failed run leaves both files, which keep their mark.
        assert_eq!(tracked_run(&root, &failed, &config, &[], true), failed);

        // The successful run rewrites `b.js` and leaves `a.js`, as an
        // incremental compiler does once the error is fixed.
        write(&root, "dist/b.js", "whole", 10);
        let succeeded = tracked_run(&root, &failed, &config, &["dist/b.js"], false);
        assert_eq!(lists(&succeeded), (vec![Str::from("dist/b.js")], vec![Str::from("dist/a.js")]));

        // The next successful run leaves both, and `a.js` keeps its mark.
        assert_eq!(tracked_run(&root, &succeeded, &config, &[], false), succeeded);

        // A failed run after it marks only what it writes.
        write(&root, "dist/c.js", "half", 10);
        let failed_again = tracked_run(&root, &succeeded, &config, &["dist/c.js"], true);
        assert_eq!(
            lists(&failed_again),
            (vec![Str::from("dist/b.js")], vec![Str::from("dist/a.js"), Str::from("dist/c.js")])
        );

        // A successful run that writes `a.js` again makes it a file like any
        // other. A marked file that changed or went is no longer owned.
        write(&root, "dist/a.js", "again", 0);
        fs::remove_file(root.join("dist/c.js")).unwrap();
        let rewritten = tracked_run(&root, &failed_again, &config, &["dist/a.js"], false);
        assert_eq!(
            lists(&rewritten),
            (vec![Str::from("dist/a.js"), Str::from("dist/b.js")], Vec::new())
        );
    }

    /// A result names the files its run left in place. A hit of it never
    /// removes them, and adds none of them to the record: checking a file
    /// gives the configuration no claim to it. The ones the configuration
    /// owned already keep their entries, so the result of the next
    /// successful run names the failed run's file again.
    #[test]
    fn a_restore_spares_the_files_its_result_left_in_place_and_adopts_none() {
        let (_tmp, root) = workspace();
        let config = config(true, &[], &["dist/skipped.js"]);
        write(&root, "dist/a.js", "a", 50);
        write(&root, "dist/junk.log", "junk", 50);
        write(&root, "dist/edited.js", "half", 50);
        let failed = tracked_run(
            &root,
            &OwnedOutputs::default(),
            &config,
            &["dist/a.js", "dist/junk.log", "dist/edited.js"],
            true,
        );
        write(&root, "dist/b.js", "b", 40);
        write(&root, "dist/old.js", "old", 40);
        write(&root, "dist/made.js", "made", 40);
        let written = ["dist/b.js", "dist/old.js", "dist/made.js"];
        let record = tracked_run(&root, &failed, &config, &written, false);
        // A sibling's file in a folder that the result's run cleaned, a
        // file from before the store knew the tree, and one the `output`
        // config leaves out.
        write(&root, "dist/theirs.js", "theirs", 40);
        write(&root, "dist/copied.js", "copied", 40);
        write(&root, "dist/skipped.js", "skipped", 40);
        let siblings = [owned(&root, &["dist/theirs.js"])];

        // The result holds `b.js`, and names these as left in place. It
        // names neither `junk.log` nor `old.js`, which go.
        let result = Result::of(&["dist/b.js"]).seen("dist", Seen::Cleans).leaving(&[
            "dist/a.js",
            "dist/edited.js",
            "dist/made.js",
            "dist/theirs.js",
            "dist/copied.js",
            "dist/skipped.js",
            "dist/missing.js",
            "../outside.js",
        ]);
        let restoring = result.begin(&record, &siblings, &config, &root);
        let expected =
            ["a.js", "b.js", "copied.js", "edited.js", "made.js", "skipped.js", "theirs.js"];
        assert_eq!(listed(&root, "dist"), expected.map(Str::from).into());

        // Someone edits a file left in place while the archive is unpacked.
        write(&root, "dist/edited.js", "by hand", 0);
        write(&root, "dist/b.js", "restored", 0);
        let next = restoring.finish(&root);
        // The record held `a.js` as a failed run's file and `made.js` as a
        // successful run's. Each keeps its mark and its stamp. The sibling's
        // file, the copied one and the edited one aren't the
        // configuration's.
        assert_eq!(marked(&next, Mark::Made), ["dist/b.js", "dist/made.js"]);
        assert_eq!(marked(&next, Mark::Failed), ["dist/a.js"]);
        assert_eq!(names(&next).len(), 3);
        for kept in ["dist/a.js", "dist/made.js"] {
            assert_eq!(next.files[&rel(kept)], record.files[&rel(kept)], "{kept}");
        }

        // The next successful run leaves them all, and its result names
        // the failed run's file again.
        let after = tracked_run(&root, &next, &config, &[], false);
        assert_eq!(
            after.left_in_place().map(|path| path.as_str()).collect::<Vec<_>>(),
            ["dist/a.js"]
        );

        // A later hit of a result that names none of them removes what the
        // configuration owns, and leaves the files it only checked.
        Result::of(&["dist/b.js"])
            .seen("dist", Seen::Spares)
            .begin(&next, &siblings, &config, &root);
        let expected = ["b.js", "copied.js", "edited.js", "skipped.js", "theirs.js"];
        assert_eq!(listed(&root, "dist"), expected.map(Str::from).into());
    }

    #[test]
    fn a_restore_removes_what_a_failed_run_wrote() {
        let (_tmp, root) = workspace();
        let config = config(true, &[], &[]);
        write(&root, "tmp/done.txt", "done", 50);
        let first = tracked_run(&root, &OwnedOutputs::default(), &config, &["tmp/done.txt"], false);
        // The failed run cleans `tmp`, then writes a file.
        fs::remove_file(root.join("tmp/done.txt")).unwrap();
        write(&root, "tmp/b.txt", "b", 10);
        let failed = tracked_run(&root, &first, &config, &["tmp/b.txt"], true);
        assert_eq!(names(&failed), ["tmp/b.txt"]);

        Result::of(&["tmp/done.txt"]).begin(&failed, &[], &config, &root);
        assert!(!root.join("tmp").as_path().exists());
    }

    /// An incremental tool rewrites only the outputs whose sources changed.
    /// The run's archive holds the files its configuration owns after it, so
    /// a hit of its result keeps the outputs the run left, and brings back
    /// one that went missing.
    #[test]
    fn a_restore_keeps_and_brings_back_the_files_a_run_left_unchanged() {
        let (_tmp, root) = workspace();
        let config = config(true, &[], &[]);
        write(&root, "dist/a.js", "a", 50);
        write(&root, "dist/b.js", "b", 50);
        let first = tracked_run(
            &root,
            &OwnedOutputs::default(),
            &config,
            &["dist/a.js", "dist/b.js"],
            false,
        );
        // The next run rewrites `b.js` alone.
        write(&root, "dist/b.js", "b, again", 10);
        let second = tracked_run(&root, &first, &config, &["dist/b.js"], false);
        let files: Vec<&str> = second.paths().map(|path| path.as_str()).collect();
        assert_eq!(files, ["dist/a.js", "dist/b.js"]);

        let (_cached, cached) = workspace();
        for path in &files {
            write(&cached, path, "cached", 30);
        }
        let both = ["a.js", "b.js"].map(Str::from);
        let next = restore(&second, &config, &cached, &files, &root);
        assert_eq!(listed(&root, "dist"), both.clone().into());
        assert_eq!(names(&next), files);

        fs::remove_file(root.join("dist/a.js")).unwrap();
        let next = restore(&next, &config, &cached, &files, &root);
        assert_eq!(listed(&root, "dist"), both.into());
        assert_eq!(names(&next), files);
    }

    /// The owned files a restore removes, and what stays in `dist`.
    #[test]
    fn a_restore_removes_the_owned_files_its_archive_lacks() {
        let (_tmp, root) = workspace();
        let config = config(true, &[], &[]);
        for path in ["stale.js", "changed.js", "archived.js", "input.js", "deep/only/x.js"] {
            write(&root, &vt_str::format!("dist/{path}"), "task", 50);
        }
        write(&root, "dist/shared/stale.js", "task", 50);
        write(&root, "dist/shared/hand.js", "mine", 50);
        let previous = owned(
            &root,
            &[
                "dist/stale.js",
                "dist/changed.js",
                "dist/archived.js",
                "dist/input.js",
                "dist/deep/only/x.js",
                "dist/shared/stale.js",
                "dist/missing.js",
            ],
        );
        write(&root, "dist/changed.js", "by hand", 10);

        let restoring = Result::of(&["dist/archived.js"]).with_input("dist/input.js").begin(
            &previous,
            &[],
            &config,
            &root,
        );
        // `stale.js` went, with the folders its removal left empty. A changed
        // file, an archived one, an input, and a folder holding someone
        // else's file stay.
        let expected = ["archived.js", "changed.js", "input.js", "shared"].map(Str::from);
        assert_eq!(listed(&root, "dist"), expected.into());
        assert_eq!(listed(&root, "dist/shared"), [Str::from("hand.js")].into());
        assert_eq!(names(&restoring.finish(&root)), ["dist/archived.js"]);
    }

    #[test]
    fn a_restore_leaves_what_the_output_config_no_longer_takes() {
        let (_tmp, root) = workspace();
        write(&root, "dist/a.js", "a", 50);
        write(&root, "lib/b.js", "b", 50);
        let previous = owned(&root, &["dist/a.js", "lib/b.js"]);
        let config = config(false, &["dist/**"], &[]);
        Result::of(&[]).begin(&previous, &[], &config, &root);
        assert!(!root.join("dist").as_path().exists());
        assert!(root.join("lib/b.js").as_path().exists());
    }

    /// A stale file gives way to a folder of the archive at its path, and a
    /// folder of stale files to a file.
    #[test]
    fn a_restore_makes_room_for_a_path_of_another_kind() {
        let (_tmp, root) = workspace();
        let config = config(true, &[], &[]);
        write(&root, "dist/entry", "file", 50);
        write(&root, "dist/pages/index.js", "x", 50);
        let previous = owned(&root, &["dist/entry", "dist/pages/index.js"]);
        let (_cached, cached) = workspace();
        write(&cached, "dist/entry/index.js", "y", 30);
        write(&cached, "dist/pages", "file", 30);

        let files = ["dist/entry/index.js", "dist/pages"];
        let next = restore(&previous, &config, &cached, &files, &root);
        assert_eq!(names(&next), files);
        assert_eq!(fs::read_to_string(root.join("dist/entry/index.js")).unwrap(), "y");
        assert_eq!(fs::read_to_string(root.join("dist/pages")).unwrap(), "file");
    }

    /// A restore writes every file of its archive, and the configuration
    /// owns them all. A file that was there, at a path where no
    /// configuration of the task owned one, enters the record as found: it
    /// may be someone else's.
    #[test]
    fn a_restore_owns_every_file_of_its_archive() {
        let (_tmp, root) = workspace();
        let config = config(false, &["gen/**"], &[]);
        write(&root, "gen/owned.txt", "task", 50);
        write(&root, "gen/edited.txt", "task", 50);
        write(&root, "gen/theirs.txt", "sibling", 50);
        write(&root, "gen/hand.txt", "mine", 50);
        let previous = owned(&root, &["gen/owned.txt", "gen/edited.txt"]);
        let siblings = [owned(&root, &["gen/theirs.txt"])];
        write(&root, "gen/edited.txt", "by hand", 40);
        let (_cached, cached) = workspace();
        let files =
            ["gen/owned.txt", "gen/edited.txt", "gen/theirs.txt", "gen/hand.txt", "gen/made.txt"];
        for path in files {
            write(&cached, path, "cached", 30);
        }

        let next = restore_next_to(&previous, &siblings, &config, &cached, &files, &root);
        for path in files {
            assert_eq!(fs::read_to_string(root.join(path)).unwrap(), "cached");
        }
        // `hand.txt` was there and was no configuration's. The others are
        // the cache's: the restore made `made.txt`, and the configuration
        // or its sibling owned a file at each other path, changed since or
        // not.
        assert_eq!(marked(&next, Mark::Found), ["gen/hand.txt"]);
        assert_eq!(
            marked(&next, Mark::Made),
            ["gen/edited.txt", "gen/made.txt", "gen/owned.txt", "gen/theirs.txt"]
        );
        assert_eq!(
            next.files[&rel("gen/hand.txt")].stamp,
            Stamp::of(&root.join("gen/hand.txt")).unwrap()
        );

        // Restoring the same result again changes nothing, so nothing is
        // written to the store: the found file stays found.
        assert_eq!(restore_next_to(&next, &siblings, &config, &cached, &files, &root), next);
    }

    /// A tree is copied with its outputs, so the record of the copy holds
    /// none of them. A hit there finds them and takes them into the record.
    /// The archive of the next run holds the ones the run left, no hit
    /// removes a found file, and a run that writes one makes it the cache's.
    #[test]
    fn a_found_file_is_archived_never_removed_and_made_by_the_next_write() {
        let (_tmp, root) = workspace();
        let config = config(true, &[], &[]);
        let files = ["dist/a.js", "dist/b.js", "dist/c.js"];
        let (_cached, cached) = workspace();
        for path in files {
            write(&root, path, "copied", 50);
            write(&cached, path, "cached", 30);
        }
        let found = restore(&OwnedOutputs::default(), &config, &cached, &files, &root);
        assert_eq!(marked(&found, Mark::Found), files);

        // An incremental run writes `b.js` alone. Its archive takes all
        // three.
        write(&root, "dist/b.js", "built", 10);
        let built = tracked_run(&root, &found, &config, &["dist/b.js"], false);
        assert_eq!(marked(&built, Mark::Found), ["dist/a.js", "dist/c.js"]);
        assert_eq!(marked(&built, Mark::Made), ["dist/b.js"]);
        assert_eq!(built.archived().map(|path| path.as_str()).collect::<Vec<_>>(), files);

        // A hit of a result without the files removes `b.js`, which a run
        // made, and leaves the found ones. So does the hit of a sibling's
        // result whose run cleaned `dist`, and no lookup refuses a result
        // over them.
        Result::of(&[]).begin(&built, &[], &config, &root);
        assert_eq!(listed(&root, "dist"), ["a.js", "c.js"].map(Str::from).into());
        let cleaning = Result::of(&[]).seen("dist", Seen::Cleans);
        cleaning.begin(&OwnedOutputs::default(), std::slice::from_ref(&built), &config, &root);
        assert_eq!(listed(&root, "dist"), ["a.js", "c.js"].map(Str::from).into());
        let beside = Result::of(&["dist/d.js"]);
        assert_eq!(beside.unknown_folder(std::slice::from_ref(&built), &config, &root), None);

        // A found file at a path where a sibling made a file since is the
        // cache's once a hit restores it.
        let sibling = [owned(&root, &["dist/a.js"])];
        let next = restore_next_to(&found, &sibling, &config, &cached, &["dist/a.js"], &root);
        assert_eq!(marked(&next, Mark::Made), ["dist/a.js"]);
        // A failed run that writes a found file marks it as its own.
        write(&root, "dist/c.js", "half", 5);
        let failed = tracked_run(&root, &found, &config, &["dist/c.js"], true);
        assert_eq!(marked(&failed, Mark::Failed), ["dist/c.js"]);
    }

    /// A hit removes a sibling's file only directly in a folder that the
    /// run of its result cleaned, and only while the file is as the sibling
    /// left it.
    #[test]
    fn a_restore_removes_a_siblings_file_only_directly_in_a_cleaned_folder() {
        let (_tmp, root) = workspace();
        let config = config(true, &[], &["out/keep.txt"]);
        let theirs = [
            "out/b.txt",
            "out/index.txt",
            "out/sub/c.txt",
            "out/changed.txt",
            "out/input.txt",
            "out/keep.txt",
            "outside/d.txt",
            "out2/e.txt",
            "top.txt",
        ];
        for path in theirs {
            write(&root, path, "sibling", 50);
        }
        write(&root, "out/f.txt", "other sibling", 50);
        let outputs = [owned(&root, &theirs), owned(&root, &["out/f.txt"])];
        write(&root, "out/changed.txt", "by hand", 10);

        // A result whose run cleaned no folder, or spared this one, leaves
        // every file.
        let result = Result::of(&["out/a.txt", "out/index.txt"]).with_input("out/input.txt");
        result.begin(&OwnedOutputs::default(), &outputs, &config, &root);
        assert_eq!(listed(&root, "out").len(), 7);
        let sparing = Result { folders: [(rel("out"), Seen::Spares)].into(), ..result };
        sparing.begin(&OwnedOutputs::default(), &outputs, &config, &root);
        assert_eq!(listed(&root, "out").len(), 7);

        let result = sparing.seen("out", Seen::Cleans);
        let restoring = result.begin(&OwnedOutputs::default(), &outputs, &config, &root);
        // `out/b.txt` and `out/f.txt` went, the files of both siblings.
        // What stays in `out`: the archive's file, the changed one, the
        // input, the one the `output` config doesn't take, and the folder
        // below, where the run may have removed nothing.
        let expected = ["changed.txt", "index.txt", "input.txt", "keep.txt", "sub"].map(Str::from);
        assert_eq!(listed(&root, "out"), expected.into());
        for kept in ["out/sub/c.txt", "outside/d.txt", "out2/e.txt", "top.txt"] {
            assert!(root.join(kept).as_path().exists(), "{kept}");
        }

        // The sibling owned `out/index.txt`, so it is the cache's once the
        // restore has overwritten it.
        write(&root, "out/a.txt", "restored", 0);
        write(&root, "out/index.txt", "restored", 0);
        let next = restoring.finish(&root);
        assert_eq!(marked(&next, Mark::Made), ["out/a.txt", "out/index.txt"]);
    }

    /// The workspace root as a cleaned folder covers the files directly in
    /// it.
    #[test]
    fn a_restore_removes_a_siblings_top_level_files_once_its_run_cleaned_the_root() {
        let (_tmp, root) = workspace();
        let config = config(true, &[], &[]);
        write(&root, "top.txt", "sibling", 50);
        write(&root, "dist/a.txt", "sibling", 50);
        let siblings = [owned(&root, &["top.txt", "dist/a.txt"])];
        let result = Result::of(&[]).seen("", Seen::Cleans);
        result.begin(&OwnedOutputs::default(), &siblings, &config, &root);
        assert!(!root.join("top.txt").as_path().exists());
        assert!(root.join("dist/a.txt").as_path().exists());
    }

    /// A result whose run saw no sibling's file in a folder tells nothing
    /// about one there. A lookup refuses it where its archive puts a file
    /// directly into a folder that holds such a file, and nowhere else.
    #[test]
    fn a_lookup_refuses_a_result_that_writes_next_to_a_siblings_file_it_knows_nothing_of() {
        let (_tmp, root) = workspace();
        let config = config(true, &[], &["out/keep.txt"]);
        let theirs = [
            "out/b.txt",
            "out/index.txt",
            "out/input.txt",
            "out/left.txt",
            "out/keep.txt",
            "out/sub/c.txt",
            "elsewhere/d.txt",
        ];
        for path in theirs {
            write(&root, path, "sibling", 50);
        }
        let siblings = [owned(&root, &theirs)];
        let refused = |result: &Result| result.unknown_folder(&siblings, &config, &root);
        let archived = ["out/a.txt", "out/index.txt"];

        // The run of this result started in an empty tree. Its archive
        // writes into `out`, where the sibling's `b.txt` is.
        assert_eq!(refused(&Result::of(&archived)), Some(rel("out")));
        // A run that saw a sibling's file in `out` settled what it does
        // there, one way or the other.
        assert_eq!(refused(&Result::of(&archived).seen("out", Seen::Cleans)), None);
        assert_eq!(refused(&Result::of(&archived).seen("out", Seen::Spares)), None);
        // What a run did in a folder says nothing about another one.
        let above = Result::of(&archived).seen("", Seen::Cleans).seen("out/sub", Seen::Cleans);
        assert_eq!(refused(&above), Some(rel("out")));

        // A result that puts no file directly into a folder leaves the
        // sibling's files there: one without an archive, one that writes
        // elsewhere, and one that writes below the folder alone.
        assert_eq!(refused(&Result::of(&[])), None);
        assert_eq!(refused(&Result::of(&["other/a.txt"])), None);
        assert_eq!(refused(&Result::of(&["out/sub/deeper/a.txt"])), None);
        assert_eq!(refused(&Result::of(&["out/sub/a.txt"])), Some(rel("out/sub")));

        // The files that no hit removes don't count: the ones the archive
        // overwrites, an input, one left in place, and one the `output`
        // config doesn't take. Only `b.txt` is left to decide on.
        let result = Result::of(&["out/a.txt", "out/b.txt", "out/index.txt"])
            .with_input("out/input.txt")
            .leaving(&["out/left.txt"]);
        assert_eq!(refused(&result), None);
        let result = Result { archive_files: archived.map(rel).into(), ..result };
        assert_eq!(refused(&result), Some(rel("out")));

        // A file that changed since the sibling left it is no longer the
        // sibling's, and neither is one that went.
        write(&root, "out/b.txt", "by hand", 10);
        assert_eq!(refused(&result), None);
        assert_eq!(refused(&Result::of(&archived)), Some(rel("out")));
        fs::remove_file(root.join("out/input.txt")).unwrap();
        fs::remove_file(root.join("out/left.txt")).unwrap();
        assert_eq!(refused(&Result::of(&archived)), None);
    }

    /// A top-level file of a sibling is directly in the workspace root.
    #[test]
    fn a_lookup_refuses_a_result_that_writes_next_to_a_siblings_top_level_file() {
        let (_tmp, root) = workspace();
        let config = config(true, &[], &[]);
        write(&root, "top.txt", "sibling", 50);
        let siblings = [owned(&root, &["top.txt"])];
        let refused = |result: &Result| result.unknown_folder(&siblings, &config, &root);
        assert_eq!(refused(&Result::of(&["mine.txt"])), Some(rel("")));
        assert_eq!(refused(&Result::of(&["dist/mine.txt"])), None);
        assert_eq!(refused(&Result::of(&["mine.txt"]).seen("", Seen::Spares)), None);
    }

    /// The archive is listed only when a sibling's file is left to decide
    /// on, so a lookup next to no such file reads no archive.
    #[test]
    fn a_lookup_lists_the_archive_only_for_a_siblings_file_it_knows_nothing_of() {
        let (_tmp, root) = workspace();
        let config = config(true, &[], &[]);
        let filter = OutputFilter::new(&config).unwrap();
        write(&root, "out/b.txt", "sibling", 50);
        let sibling = owned(&root, &["out/b.txt"]);
        let listed = std::cell::Cell::new(0);
        let refused = |siblings: &[&OwnedOutputs], result: &Result| {
            let is_input = result.is_input();
            unknown_folder(siblings, &filter, result.says(&is_input), || {
                listed.set(listed.get() + 1);
                result.archive_files.clone()
            })
        };

        let result = Result::of(&["out/a.txt"]);
        assert_eq!(refused(&[], &result), None);
        assert_eq!(
            refused(&[&sibling], &Result::of(&["out/a.txt"]).seen("out", Seen::Spares)),
            None
        );
        assert_eq!(listed.get(), 0);
        assert_eq!(refused(&[&sibling], &result), Some(rel("out")));
        assert_eq!(listed.get(), 1);
    }

    /// What a run did to its siblings' files tells, folder by folder,
    /// whether it cleans the folder, spares it, or neither.
    #[test]
    fn a_run_is_seen_to_clean_or_spare_each_folder_of_its_siblings_files() {
        let (_tmp, root) = workspace();
        let files = [
            "cleaned/a.txt",
            "cleaned/index.txt",
            "cleaned/deep/b.txt",
            "spared/stale.txt",
            "spared/kept.txt",
            "spared/common.txt",
            "rewritten/common.txt",
            "untouched/c.txt",
            "edited/d.txt",
            "swapped/e",
            "top.txt",
        ];
        for path in files {
            write(&root, path, "sibling", 50);
        }
        let sibling = owned(&root, &files);
        // Something else changes a file before the run starts.
        write(&root, "edited/d.txt", "by hand", 40);
        let intact = sibling.intact(&root);
        assert_eq!(names(&intact).len(), files.len() - 1);
        assert!(!names(&intact).contains(&"edited/d.txt"));
        // A run that touches nothing spares every folder.
        let seen = seen_in_folders(&root, [&intact]);
        assert_eq!(seen.len(), 7);
        assert!(seen.values().all(|seen| *seen == Seen::Spares));

        // The run empties `cleaned` and writes `cleaned/index.txt` again.
        fs::remove_dir_all(root.join("cleaned")).unwrap();
        write(&root, "cleaned/index.txt", "run", 10);
        // It removes one file of `spared`, writes another again, and leaves
        // the third.
        fs::remove_file(root.join("spared/stale.txt")).unwrap();
        write(&root, "spared/common.txt", "run", 10);
        // It writes the one file of `rewritten` again, removes `top.txt`
        // and the changed file, and makes a folder where a file was.
        write(&root, "rewritten/common.txt", "run", 10);
        fs::remove_file(root.join("top.txt")).unwrap();
        fs::remove_file(root.join("edited/d.txt")).unwrap();
        fs::remove_file(root.join("swapped/e")).unwrap();
        write(&root, "swapped/e/f.txt", "run", 10);

        let seen = seen_in_folders(&root, [&intact]);
        let expected = [
            ("", Seen::Cleans),
            ("cleaned", Seen::Cleans),
            ("cleaned/deep", Seen::Cleans),
            ("spared", Seen::Spares),
            ("untouched", Seen::Spares),
        ];
        assert_eq!(seen, expected.map(|(folder, seen)| (rel(folder), seen)).into());

        // The files of every sibling count together: a second sibling's
        // file that the run left makes the run spare `cleaned`.
        write(&root, "cleaned/other.txt", "other sibling", 50);
        let other = owned(&root, &["cleaned/other.txt"]);
        let seen = seen_in_folders(&root, [&intact, &other]);
        assert_eq!(seen[&rel("cleaned")], Seen::Spares);
        assert_eq!(seen[&rel("cleaned/deep")], Seen::Cleans);
    }

    /// An archive can list a name that leaves the workspace. Unpacking skips
    /// it, and the file out there is never a configuration's to remove, even
    /// one that appears during the restore.
    #[test]
    fn a_restore_never_owns_a_file_outside_the_workspace() {
        let (_tmp, tmp_root) = workspace();
        let root = tmp_root.join("workspace");
        fs::create_dir_all(&root).unwrap();
        let config = config(true, &[], &[]);
        let restoring = Result::of(&["../outside.txt", "dist/../../outside.txt"]).begin(
            &OwnedOutputs::default(),
            &[],
            &config,
            &root,
        );
        write(&tmp_root, "outside.txt", "theirs", 0);
        assert!(restoring.finish(&root).is_empty());
    }

    #[test]
    fn a_link_is_owned_and_removed_as_itself() {
        let (_tmp, root) = workspace();
        let config = config(true, &[], &[]);
        write(&root, "store/pkg/index.js", "x", 50);
        fs::create_dir_all(root.join("dist")).unwrap();
        #[cfg(unix)]
        std::os::unix::fs::symlink("../store/pkg", root.join("dist/pkg")).unwrap();
        #[cfg(windows)]
        std::os::windows::fs::symlink_dir(r"..\store\pkg", root.join("dist/pkg")).unwrap();
        let previous = owned(&root, &["dist/pkg"]);
        assert_eq!(names(&previous), ["dist/pkg"]);

        Result::of(&[]).begin(&previous, &[], &config, &root);
        assert!(!root.join("dist").as_path().exists());
        assert!(root.join("store/pkg/index.js").as_path().exists());
    }

    #[test]
    fn owned_outputs_round_trip() {
        let (_tmp, root) = workspace();
        let config = config(true, &[], &[]);
        write(&root, "dist/a.js", "a", 50);
        write(&root, "dist/b.js", "bb", 40);
        write(&root, "dist/c.js", "ccc", 40);
        // One file of a successful run, one of a failed run, and one that
        // was there before a hit.
        let (_cached, cached) = workspace();
        for path in ["dist/a.js", "dist/c.js"] {
            write(&cached, path, "cached", 30);
        }
        let previous = owned(&root, &["dist/a.js"]);
        let restored = restore(&previous, &config, &cached, &["dist/a.js", "dist/c.js"], &root);
        let outputs = tracked_run(&root, &restored, &config, &["dist/b.js"], true);
        assert_eq!(marked(&outputs, Mark::Made), ["dist/a.js"]);
        assert_eq!(marked(&outputs, Mark::Failed), ["dist/b.js"]);
        assert_eq!(marked(&outputs, Mark::Found), ["dist/c.js"]);
        assert_eq!(OwnedOutputs::decode(&outputs.encode().unwrap()).unwrap(), outputs);
        let empty = OwnedOutputs::default();
        assert!(empty.is_empty());
        assert_eq!(OwnedOutputs::decode(&empty.encode().unwrap()).unwrap(), empty);
        assert!(OwnedOutputs::decode(b"not owned outputs").is_err());
    }
}
