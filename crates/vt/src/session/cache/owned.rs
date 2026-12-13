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
//!   the files its result names as left in place (see below).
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
//! - A hit leaves those files alone and takes each into the record as a
//!   failed run's file, whether or not the worktree's record held it, so
//!   the result of the next successful run there names it again.
//!
//! # What a hit removes
//!
//! Before it unpacks, a hit removes the files that its archive lacks among:
//!
//! - the files its configuration owns, a failed run's too, and
//! - the files a sibling owns directly in a folder that a run of the
//!   configuration cleans.
//!
//! The store keeps what a run of each configuration was seen to do to its
//! siblings' files in a folder. Before a run starts, the cache notes the
//! siblings' files that are as recorded (see [`OwnedOutputs::intact`]). When
//! the run is done, each folder that directly held some of them tells one of
//! three things (see [`seen_in_folders`]):
//!
//! - The run removed at least one and left none as it was: it cleans the
//!   folder, as a build tool empties the one output folder all its modes
//!   write to.
//! - The run left at least one as it was: it spares the folder, whatever
//!   else it removed there, as a tool that writes next to another target's
//!   files, or that removes one stale file by name.
//! - The run wrote them all again: nothing. Two targets that write side by
//!   side may both write one common file.
//!
//! A failed run may have stopped before it cleaned a folder, so it tells
//! only the first of these. The latest run that tells something replaces
//! what the store holds. A hit of a configuration that cleans a folder
//! removes its siblings' files there, and a hit of one that spares it
//! removes none. A configuration that no run showed next to a sibling's file
//! in a folder is taken to do what its siblings do: its hit removes their
//! files there if one of them cleans the folder. The first mode that built
//! into an empty folder is such a configuration. What a run does in a folder
//! says nothing about the folders below it. The store keeps what its runs
//! showed for every worktree that uses it, so the hits of one worktree use
//! what the runs of another showed.
//!
//! A hit never removes a file that changed since its configuration left it,
//! a file that was there before a hit restored it, a file its result names
//! as an input or as left in place, a file the `output` config doesn't
//! take, or a file outside the workspace.

use std::{
    collections::{BTreeMap, BTreeSet},
    io, iter,
    time::UNIX_EPOCH,
};

use anyhow::Context as _;
use rustc_hash::{FxHashMap, FxHashSet};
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

    /// Start a restore of `result`, a result of the configuration. Remove
    /// the files under `root` that the result's archive doesn't hold, that
    /// the result names neither as an input nor as left in place, and that
    /// `filter` takes, among the files the configuration owns and the files
    /// its `siblings` own directly in a folder that a run of it cleans.
    /// Each goes only while it is as its owner left it, and a file that was
    /// there before a hit restored it stays. Then remove the folders this
    /// leaves empty.
    ///
    /// # Errors
    ///
    /// Returns an error if a file can't be removed.
    pub fn begin_restore(
        &self,
        siblings: &Siblings,
        filter: &OutputFilter<'_>,
        result: RestoredResult<'_>,
        root: &AbsolutePath,
    ) -> anyhow::Result<Restoring> {
        let RestoredResult { archive_files, is_input, left_in_place } = result;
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
                .chain(&siblings.outputs)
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
        // names. The result's run left them where a failed run wrote them,
        // and so does the restore.
        let left_in_place: Vec<RelativePathBuf> = left_in_place
            .keys()
            .filter(|path| stays_inside(path) && filter.takes(path) && !in_archive.contains(path))
            .cloned()
            .collect();
        let named: FxHashSet<&RelativePathBuf> = left_in_place.iter().collect();
        // A run of the configuration removes its siblings' files from the
        // folders it cleans, and leaves their other files.
        let cleaned = siblings
            .outputs
            .iter()
            .flat_map(|outputs| outputs.taken(filter))
            .filter(|(path, _)| siblings.cleans_folder_of(path));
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
        Ok(Restoring { archive_files, found, left_in_place })
    }
}

/// What a hit takes from the result it restores.
#[derive(Clone, Copy)]
pub struct RestoredResult<'a> {
    /// The files the result's archive holds.
    pub archive_files: &'a [RelativePathBuf],
    /// Whether the result names a path as an input.
    pub is_input: &'a dyn Fn(&RelativePathBuf) -> bool,
    /// The files that the result's run left in place: a failed run wrote
    /// them, and the result names each with its content hash without
    /// holding it.
    pub left_in_place: &'a BTreeMap<RelativePathBuf, u64>,
}

/// The other configurations of the task whose result a hit restores.
#[derive(Debug, Default)]
pub struct Siblings {
    /// The files each of them owns.
    pub outputs: Vec<OwnedOutputs>,
    /// The folders that a run of the configuration that hit cleans of its
    /// siblings' files: a run showed that it does, or no run showed what it
    /// does there and a run of a sibling cleans the folder. The empty
    /// folder is the workspace root.
    pub cleaned: Vec<RelativePathBuf>,
}

impl Siblings {
    /// Whether `path` sits directly in a cleaned folder. What a run does in
    /// a folder says nothing about the folders below it.
    fn cleans_folder_of(&self, path: &RelativePathBuf) -> bool {
        path.parent().is_some_and(|parent| {
            self.cleaned.iter().any(|folder| folder.as_str() == parent.as_str())
        })
    }
}

/// What a run did to the files that its siblings owned directly in a
/// folder.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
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
    /// The files the result names as left in place.
    left_in_place: Vec<RelativePathBuf>,
}

impl Restoring {
    /// What the configuration owns once the archive is unpacked under
    /// `root`: the archive's files, as the restore left them, and the files
    /// the result names as left in place, as a failed run's.
    #[must_use]
    pub fn finish(self, root: &AbsolutePath) -> OwnedOutputs {
        let Self { archive_files, found, left_in_place } = self;
        let left = left_in_place.into_iter().map(|path| (path, Mark::Failed));
        let restored = archive_files.into_iter().map(|path| {
            let mark = if found.contains(&path) { Mark::Found } else { Mark::Made };
            (path, mark)
        });
        let files = left
            .chain(restored)
            .filter_map(|(path, mark)| {
                let stamp = Stamp::of(&root.join(path.as_str()))?;
                Some((path, Owned { stamp, mark }))
            })
            .collect();
        OwnedOutputs { files }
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

    /// Siblings that own `outputs`, next to a configuration whose runs clean
    /// the folders `cleaned`.
    fn siblings<const N: usize>(outputs: [OwnedOutputs; N], cleaned: &[&str]) -> Siblings {
        Siblings { outputs: outputs.into(), cleaned: cleaned.iter().copied().map(rel).collect() }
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
    /// `input` as an input, and that names `left_in_place` as the files its
    /// run left in place.
    struct Result {
        archive_files: Vec<RelativePathBuf>,
        input: Option<RelativePathBuf>,
        left_in_place: BTreeMap<RelativePathBuf, u64>,
    }

    impl Result {
        fn of(archive_files: &[&str]) -> Self {
            Self {
                archive_files: archive_files.iter().copied().map(rel).collect(),
                input: None,
                left_in_place: BTreeMap::new(),
            }
        }

        fn with_input(self, input: &str) -> Self {
            Self { input: Some(rel(input)), ..self }
        }

        fn leaving(self, left_in_place: &[&str]) -> Self {
            let left_in_place = left_in_place.iter().map(|path| (rel(path), 0)).collect();
            Self { left_in_place, ..self }
        }

        /// Start a restore of the result, as a hit of a configuration that
        /// owns `previous` does next to `siblings`.
        fn begin(
            &self,
            previous: &OwnedOutputs,
            siblings: &Siblings,
            config: &ResolvedGlobConfig,
            root: &AbsolutePath,
        ) -> Restoring {
            let filter = OutputFilter::new(config).unwrap();
            let result = RestoredResult {
                archive_files: &self.archive_files,
                is_input: &|path| self.input.as_ref() == Some(path),
                left_in_place: &self.left_in_place,
            };
            previous.begin_restore(siblings, &filter, result, root).unwrap()
        }
    }

    /// Restore `files`, archived as they are under `from`, into `root`, as a
    /// hit of a configuration that owns `previous` does next to `siblings`.
    /// Returns what the configuration owns then.
    fn restore_next_to(
        previous: &OwnedOutputs,
        siblings: &Siblings,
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
        restore_next_to(previous, &Siblings::default(), config, from, files, root)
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
    /// removes them, and takes each into the record as a failed run's file,
    /// whether or not the configuration owned it, so the result of the next
    /// successful run names it again.
    #[test]
    fn a_restore_spares_and_adopts_the_files_its_result_left_in_place() {
        let (_tmp, root) = workspace();
        let config = config(true, &[], &["dist/skipped.js"]);
        write(&root, "dist/a.js", "a", 50);
        write(&root, "dist/junk.log", "junk", 50);
        let failed = tracked_run(
            &root,
            &OwnedOutputs::default(),
            &config,
            &["dist/a.js", "dist/junk.log"],
            true,
        );
        write(&root, "dist/b.js", "b", 40);
        write(&root, "dist/old.js", "old", 40);
        write(&root, "dist/made.js", "made", 40);
        let written = ["dist/b.js", "dist/old.js", "dist/made.js"];
        let record = tracked_run(&root, &failed, &config, &written, false);
        // A sibling's file in a folder that the configuration cleans, a
        // file from before the store knew the tree, and one the `output`
        // config leaves out.
        write(&root, "dist/theirs.js", "theirs", 40);
        write(&root, "dist/copied.js", "copied", 40);
        write(&root, "dist/skipped.js", "skipped", 40);
        let siblings = siblings([owned(&root, &["dist/theirs.js"])], &["dist"]);

        // The result holds `b.js`, and names these as left in place. It
        // names neither `junk.log` nor `old.js`, which go.
        let result = Result::of(&["dist/b.js"]).leaving(&[
            "dist/a.js",
            "dist/made.js",
            "dist/theirs.js",
            "dist/copied.js",
            "dist/skipped.js",
            "dist/missing.js",
            "../outside.js",
        ]);
        let restoring = result.begin(&record, &siblings, &config, &root);
        let expected =
            ["a.js", "b.js", "copied.js", "made.js", "skipped.js", "theirs.js"].map(Str::from);
        assert_eq!(listed(&root, "dist"), expected.into());

        write(&root, "dist/b.js", "restored", 0);
        let next = restoring.finish(&root);
        assert_eq!(marked(&next, Mark::Made), ["dist/b.js"]);
        let left = ["dist/a.js", "dist/copied.js", "dist/made.js", "dist/theirs.js"];
        assert_eq!(marked(&next, Mark::Failed), left);
        assert_eq!(names(&next).len(), 5);

        // The next successful run leaves them all, and its result names
        // the same four.
        let after = tracked_run(&root, &next, &config, &[], false);
        assert_eq!(after.left_in_place().map(|path| path.as_str()).collect::<Vec<_>>(), left);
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

        Result::of(&["tmp/done.txt"]).begin(&failed, &Siblings::default(), &config, &root);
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
            &Siblings::default(),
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
        Result::of(&[]).begin(&previous, &Siblings::default(), &config, &root);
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
        let siblings = siblings([owned(&root, &["gen/theirs.txt"])], &[]);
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
        // made, and leaves the found ones. So does the hit of a sibling
        // whose runs clean `dist`.
        Result::of(&[]).begin(&built, &Siblings::default(), &config, &root);
        assert_eq!(listed(&root, "dist"), ["a.js", "c.js"].map(Str::from).into());
        let cleaning = siblings([built], &["dist"]);
        Result::of(&[]).begin(&OwnedOutputs::default(), &cleaning, &config, &root);
        assert_eq!(listed(&root, "dist"), ["a.js", "c.js"].map(Str::from).into());

        // A found file at a path where a sibling made a file since is the
        // cache's once a hit restores it.
        let sibling = siblings([owned(&root, &["dist/a.js"])], &[]);
        let next = restore_next_to(&found, &sibling, &config, &cached, &["dist/a.js"], &root);
        assert_eq!(marked(&next, Mark::Made), ["dist/a.js"]);
        // A failed run that writes a found file marks it as its own.
        write(&root, "dist/c.js", "half", 5);
        let failed = tracked_run(&root, &found, &config, &["dist/c.js"], true);
        assert_eq!(marked(&failed, Mark::Failed), ["dist/c.js"]);
    }

    /// A hit removes a sibling's file only directly in a folder that a run
    /// of its configuration cleans, and only while the file is as the
    /// sibling left it.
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

        // Without a cleaned folder, every file stays.
        let result = Result::of(&["out/a.txt", "out/index.txt"]).with_input("out/input.txt");
        result.begin(&OwnedOutputs::default(), &siblings(outputs.clone(), &[]), &config, &root);
        assert_eq!(listed(&root, "out").len(), 7);

        let restoring =
            result.begin(&OwnedOutputs::default(), &siblings(outputs, &["out"]), &config, &root);
        // `out/b.txt` and `out/f.txt` went, the files of both siblings.
        // What stays in `out`: the archive's file, the changed one, the
        // input, the one the `output` config doesn't take, and the folder
        // below, where a run of the configuration may remove nothing.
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
    fn a_restore_removes_a_siblings_top_level_files_once_its_runs_clean_the_root() {
        let (_tmp, root) = workspace();
        let config = config(true, &[], &[]);
        write(&root, "top.txt", "sibling", 50);
        write(&root, "dist/a.txt", "sibling", 50);
        let siblings = siblings([owned(&root, &["top.txt", "dist/a.txt"])], &[""]);
        Result::of(&[]).begin(&OwnedOutputs::default(), &siblings, &config, &root);
        assert!(!root.join("top.txt").as_path().exists());
        assert!(root.join("dist/a.txt").as_path().exists());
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
            &Siblings::default(),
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

        Result::of(&[]).begin(&previous, &Siblings::default(), &config, &root);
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
