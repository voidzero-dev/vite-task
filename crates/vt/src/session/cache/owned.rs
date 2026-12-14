//! The files that runs and hits put into a worktree, so a hit can remove the
//! ones that the run of its result removed, and a run's archive can hold the
//! ones the run used and left as they were.
//!
//! A hit unpacks its result's archive over the tree. A file that an earlier
//! run or hit left there, and that the result lacks, would stay: after states
//! A, B and A again, the tree would hold B's outputs next to A's, which a run
//! on A may not leave. An incremental tool rewrites only the outputs whose
//! sources changed, and its result depends on the others too. So the local
//! store keeps the files that runs and hits put into each worktree, each with
//! its [`Stamp`]. A result keeps what its run did to the recorded files it
//! found, a hit does the same to the ones it finds, and a run's archive
//! holds the recorded files that the run used and left as they were.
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
//!   writes, except a file the task also read that the configuration didn't
//!   own, that the run didn't make, and that no owner vouches for (see
//!   [`super::state`]): that may be a source file it edits in place, as a
//!   formatter does.
//! - After a hit: the files its archive holds, as the hit restored them, and
//!   the files it owned before that the hit left where they were: the ones
//!   its result names as left in place, and the ones the result's run left
//!   (see below for both). A hit of a result that is bound to its tree
//!   removes nothing, so the configuration keeps every file it owned.
//!
//! The record keeps which file each one is, where the platform tells (see
//! [`FileId`]). A file is as recorded while its size and modification time
//! are: the id only shows that a run replaced a file.
//!
//! # What a run's archive takes
//!
//! The archive of a successful run holds the files the run wrote. Of the
//! files its configuration owns that the run left as they were, it holds
//! (see [`OwnedOutputs::carried`]):
//!
//! - every one, for a task whose `output` config lists globs alone, or
//!   whose run tracking didn't record: the globs are the user's list;
//! - every one, for a run that carried state in (see [`super::state`]): the
//!   state stands for the outputs that its tool skipped;
//! - otherwise the ones the run read. A tool that compares an output with
//!   what it would write, and skips the write, reads the output. A file that
//!   the run neither wrote nor read may belong to another state of the task,
//!   such as the folder that another value of an input file picks. A hit of
//!   this run's result must not put that file back.
//!
//! The configuration still owns a file that the archive leaves out, and the
//! result tells that its run left the file.
//!
//! # Scans
//!
//! A run reads the records of its task before the task starts, in a lookup
//! that finds a recorded file, and in a restore. Each time, it
//! drops the owned files that are no longer as recorded, writes the records
//! back, and deletes a record that holds nothing. So a path that several
//! configurations wrote in turn stays in the record of the last one, and the
//! time a scan takes follows the files in the tree, whatever the number of
//! configurations that ran there. A scan looks at each path once (see
//! [`Now`]). A dry run changes no record.
//!
//! # State entries and whole records
//!
//! For a task with inferred outputs, a record also lists the files that the
//! configuration's last run both read and wrote, and the known state it
//! read: each as the run left it, and with whether it carried something into
//! the run (see [`super::state`]). A hit keeps the entries whose files it
//! restored or left as they were, and adds the state files of its result. A
//! state entry gives no claim to its file: no hit removes a file over one,
//! and a scan drops one only when its file is gone.
//!
//! A record is whole while its owned files are every output of the
//! configuration's last run or hit. The record of a run is whole when the
//! run's result is. The record of a hit is whole when its result is and the
//! record holds every file that the result's run left in place. A record that
//! loses an owned file to a scan is no longer whole. An incremental run that
//! starts from the files of a whole record has a whole result.
//!
//! # Files that were there before a hit
//!
//! A hit overwrites a file that is already at a path of its archive. The
//! file is the cache's if the configuration or a sibling owns a file at that
//! path that a run wrote or a hit made, or if a run of one of them made the
//! very file that is there. Otherwise it may be someone else's: a hand-made
//! file that an output glob matched, or an output from before the store knew
//! the worktree, as in a tree copied with its `dist`. The record keeps such
//! a file as found:
//!
//! - A run that leaves it unchanged takes it into its archive as it does
//!   any other file of the record (see above), so the result of an
//!   incremental run in a copied tree, which carries its tool's state in,
//!   holds the outputs the run skipped.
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
//! - The archive of a successful run leaves out the files that a failed run
//!   wrote. A tool that cleans its output folder removes its old files
//!   itself, so they are gone when the archive is made.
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
//! A result keeps what its run did to the recorded files it found: the
//! files that the configurations of the task owned, the run's own
//! configuration's too, each as recorded when the run started (see
//! [`OwnedOutputs::scanned`]). Before the run starts, the cache also lists
//! the files directly in each folder that directly holds one (see
//! [`Listing`]). When the run is done, a recorded file is left if it is
//! still as recorded, and removed if no file is at its path. One that the
//! run wrote again tells nothing: two targets that write side by side may
//! both write one common file. What the run did then goes into its result
//! in one of two forms (see [`told`]):
//!
//! - The run emptied a folder: it removed at least one recorded file
//!   directly in it, none of the files that the folder held before the run
//!   is as it was, and the run listed the folder, removed it, or made it or
//!   a folder above it anew. A build tool empties the one output folder
//!   that all its modes write to this way. A hit removes every recorded
//!   file directly in such a folder.
//! - In any other folder, the result names each file that the run removed
//!   and each that it left. A hit removes the first and leaves the second.
//!   A file that the run left stands for itself alone: a tool that writes
//!   next to another target's files may still remove a stale file by a name
//!   that no file had during the run.
//!
//! Before it unpacks, a hit removes the recorded files that its result tells
//! it to and that its archive lacks. Whether a tool cleans a folder can
//! depend on its inputs, such as a config file, so what one run did holds
//! for the result of that run and for no other result of the configuration.
//! What a run did in a folder says nothing about the folders below it.
//!
//! A hit never removes a file that changed since its configuration left it,
//! a file that was there before a hit restored it, a file its result names
//! as an input or as left in place, a file the `output` config doesn't
//! take, or a file outside the workspace. A hit of a result that is bound to
//! its tree removes no file at all: the archive of such a result may lack
//! the outputs its tool skipped (see [`super::state`]).
//!
//! # A recorded file that a result says nothing about
//!
//! The run of a result may have started in a tree without a file that is
//! there now: another state of the task wrote it since, or another
//! configuration did. The result then doesn't tell whether a run in its
//! state removes the file. A lookup refuses a result next to a recorded file
//! that its archive lacks and that it tells nothing about, in whatever
//! folder the file is (see [`unsettled_folder`]). The task runs next to the
//! file instead, and its result, stored under the same key, tells what the
//! run did to it. A result that is bound to its tree removes nothing, so no
//! file keeps a lookup from taking it.
//!
//! # Where the records are kept
//!
//! The records have a database of their own, `worktrees.db`, in the folder
//! `worktrees/v<M>` of the task cache, where `M` is
//! [`WORKTREE_RECORDS_VERSION`]. The results are in another folder there,
//! which the cache version names. A record describes a tree and names no
//! result, and each use checks each file against its stamp, so the records
//! outlive the results: `vp cache clean` leaves them, and a `vp` with
//! another cache version reads them. Without its record, an output in a tree
//! is a file that no run or hit is known to have made, and the next result of
//! an incremental task there is bound to the tree (see [`super::state`]).
//!
//! The records of a worktree go when no run used the worktree for the idle
//! limit, when its folder is gone, and with `vp cache clean --all`.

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

use super::{
    deserialize_cache,
    fs_facts::{FileId, Reference},
    serialize_cache,
    state::{Before, Classified, Held, StateFile, Tracked, Was},
};

/// The version of the worktree records: of the database that holds them, and
/// of what they say.
///
/// Bump this whenever one of these changes in an incompatible way: the
/// layout of the records database, the encoding of [`OwnedOutputs`], what an
/// entry means or which rule writes it, or what names a configuration or a
/// task in the database.
///
/// The version names the folder of the records (`worktrees/v1`) and is
/// hashed into the name of every configuration (see
/// `super::model::configuration`). The cache version, which names the
/// folder of the results, is in neither, so a new one keeps the records.
///
/// A new encoding of `CacheEntryKey` or of the tracked envs needs no bump. It
/// gives every configuration a new name, and a record under an old name
/// reads as another configuration of its task: its files are a sibling's,
/// which a run and a hit treat as the files of another mode.
pub const WORKTREE_RECORDS_VERSION: u32 = 1;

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
        Looked::at(path).stamp
    }

    /// The stamp of the file or link behind `metadata`.
    fn in_metadata(metadata: &std::fs::Metadata) -> Option<Self> {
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

/// What one look at a path found.
#[derive(Debug, Clone, Copy)]
struct Looked {
    /// The stamp of the file or link there.
    stamp: Option<Stamp>,
    /// The id of that file or link, where the look gave it (see
    /// [`FileId::in_metadata`]).
    id: Option<FileId>,
    /// Whether nothing is there: no file, link or folder.
    gone: bool,
    /// Whether a folder is there.
    folder: bool,
}

impl Looked {
    fn at(path: &AbsolutePath) -> Self {
        #[cfg(test)]
        looks::record(path);
        match std::fs::symlink_metadata(path.as_path()) {
            Ok(metadata) => {
                let stamp = Stamp::in_metadata(&metadata);
                let id = stamp.and_then(|_| FileId::in_metadata(&metadata));
                Self { stamp, id, gone: false, folder: metadata.is_dir() }
            }
            Err(err) => Self {
                stamp: None,
                id: None,
                // A folder above the path that is a file now holds nothing
                // either.
                gone: matches!(err.kind(), io::ErrorKind::NotFound | io::ErrorKind::NotADirectory),
                folder: false,
            },
        }
    }
}

/// How many times each path was looked at, for the tests that prove a scan
/// looks at a path once. A test looks at files in a temporary folder of its
/// own, so it sees the counts of its files alone.
#[cfg(test)]
pub(super) mod looks {
    use std::sync::{Mutex, PoisonError};

    use rustc_hash::FxHashMap;
    use vt_path::{AbsolutePath, AbsolutePathBuf};

    static LOOKS: Mutex<Option<FxHashMap<AbsolutePathBuf, usize>>> = Mutex::new(None);

    pub(super) fn record(path: &AbsolutePath) {
        let mut looks = LOOKS.lock().unwrap_or_else(PoisonError::into_inner);
        *looks.get_or_insert_default().entry(path.to_absolute_path_buf()).or_default() += 1;
    }

    /// How many times the path `path` was looked at so far. The paths are
    /// compared by their components, so the separators that the caller
    /// joined them with make no difference.
    pub fn at(path: &AbsolutePath) -> usize {
        let looks = LOOKS.lock().unwrap_or_else(PoisonError::into_inner);
        looks
            .iter()
            .flatten()
            .filter(|(looked, _)| looked.as_path() == path.as_path())
            .map(|(_, count)| count)
            .sum()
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

    /// Whether the config takes `path` as an output.
    #[must_use]
    pub fn takes(&self, path: &RelativePathBuf) -> bool {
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
    /// What tells which files carried state into the run.
    pub accesses: Accesses<'a>,
    /// The folders the run listed, whatever the `input` config leaves out.
    /// `None` for a run that tracking didn't record.
    pub listed: Option<&'a FxHashSet<RelativePathBuf>>,
    /// A time before the task started, if the file system gave one: a
    /// folder created later is one the run made.
    pub reference: Option<Reference>,
}

impl FinishedRun<'_> {
    fn ignores(&self, path: &RelativePathBuf) -> bool {
        self.ignored_outputs
            .is_some_and(|ignored| ignored.iter().any(|ignored| is_in_or_below(path, ignored)))
    }
}

/// What a finished run tells about the state it carried in (see
/// [`super::state`]).
#[derive(Debug, Default, Clone, Copy)]
pub enum Accesses<'a> {
    /// The task's outputs aren't inferred: its results are whole, and its
    /// configurations record no state.
    #[default]
    NotInferred,
    /// The task's outputs are inferred, and tracking didn't record the run
    /// in full.
    Unrecorded,
    /// The task's outputs are inferred, and tracking recorded this.
    Recorded(Tracked<'a>),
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
    /// configuration of the task had a claim. It may be someone else's, so
    /// no hit removes it.
    Found,
}

/// A file a configuration owns.
#[derive(Debug, Clone, Copy, PartialEq, Eq, SchemaWrite, SchemaRead)]
struct Owned {
    /// The file as the configuration left it.
    stamp: Stamp,
    mark: Mark,
    /// Which file it is, where the platform tells. Whether a file is as
    /// recorded goes by its stamp alone.
    id: Option<FileId>,
}

/// A file that the last run of a configuration both read and wrote, or that
/// it read as known state (see [`super::state`]).
#[derive(Debug, Clone, Copy, PartialEq, Eq, SchemaWrite, SchemaRead)]
struct StateEntry {
    /// The file as the configuration left it.
    stamp: Stamp,
    /// Which file it is, where the platform tells.
    id: Option<FileId>,
    /// Whether the file carried something into the run. A file that the run
    /// made didn't.
    carried: bool,
}

/// What the runs and hits of one configuration left in a worktree: the files
/// they put there and the state entries of its last run, by
/// workspace-relative path, each as they left it.
#[derive(Debug, Clone, PartialEq, Eq, SchemaWrite, SchemaRead)]
pub struct OwnedOutputs {
    files: BTreeMap<RelativePathBuf, Owned>,
    state: BTreeMap<RelativePathBuf, StateEntry>,
    /// Whether the owned files are every output of the configuration's last
    /// run or hit (see the module docs).
    whole: bool,
}

impl Default for OwnedOutputs {
    fn default() -> Self {
        Self { files: BTreeMap::new(), state: BTreeMap::new(), whole: true }
    }
}

impl OwnedOutputs {
    /// Whether the record holds nothing: the store keeps no such record.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.files.is_empty() && self.state.is_empty()
    }

    /// Whether the configuration owns no file.
    #[must_use]
    pub fn owns_nothing(&self) -> bool {
        self.files.is_empty()
    }

    /// Whether the record is whole.
    #[must_use]
    pub const fn is_whole(&self) -> bool {
        self.whole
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

    /// The owned files that the archive of a successful run's result takes
    /// besides the files the run wrote, which it takes anyway: sorted, and
    /// among [`Self::archived`].
    ///
    /// `classified` describes a run of a task with inferred outputs that
    /// tracking recorded, and `read` tells whether that run read a path,
    /// whatever the `input` config leaves out. The archive of such a run
    /// takes an owned file that the run read: a tool that compares and
    /// skips depends on it. It takes every owned file when the run carried
    /// state in, because the state stands for the outputs the tool skipped,
    /// and when the result is bound to its tree. A file that the run
    /// neither wrote nor read, without state, may be the output of another
    /// state of the task, and stays out: the configuration still owns it,
    /// and the result tells that its run left it (see [`told`]).
    ///
    /// Without `classified` the archive takes them all: the task's `output`
    /// globs are the user's complete list.
    pub fn carried<'a>(
        &'a self,
        classified: Option<&Classified>,
        read: impl Fn(&RelativePathBuf) -> bool + 'a,
    ) -> impl Iterator<Item = &'a RelativePathBuf> {
        let all =
            classified.is_none_or(|classified| !classified.whole || !classified.state.is_empty());
        self.archived().filter(move |path| all || read(path))
    }

    /// The paths of the state entries whose files carried something into
    /// the configuration's last run, sorted.
    #[cfg(test)]
    pub fn carried_state(&self) -> impl Iterator<Item = &RelativePathBuf> {
        self.state.iter().filter(|(_, entry)| entry.carried).map(|(path, _)| path)
    }

    /// The paths of the state entries, sorted: the files that the
    /// configuration's last run both read and wrote, made by it or not, and
    /// the known state it read.
    pub fn state_files(&self) -> impl Iterator<Item = &RelativePathBuf> {
        self.state.keys()
    }

    /// # Errors
    ///
    /// Returns an error if encoding or compressing fails.
    pub fn encode(&self) -> anyhow::Result<Vec<u8>> {
        Ok(zstd::bulk::compress(&serialize_cache(self)?, 0)?)
    }

    /// # Errors
    ///
    /// Returns an error if `bytes` isn't what [`Self::encode`] made.
    pub fn decode(bytes: &[u8]) -> anyhow::Result<Self> {
        Ok(deserialize_cache(&zstd::decode_all(bytes)?)?)
    }

    /// The owned files that `filter` takes as outputs.
    fn taken<'a>(
        &'a self,
        filter: &'a OutputFilter<'_>,
    ) -> impl Iterator<Item = (&'a RelativePathBuf, &'a Owned)> {
        self.files.iter().filter(|(path, _)| filter.takes(path))
    }

    /// The record as a scan leaves it, from what `now` finds: without the
    /// owned files that aren't as recorded, and without the state entries
    /// whose files are gone. A record that loses an owned file is no longer
    /// whole.
    ///
    /// The owned files that stay are as the configuration left them. Taken
    /// before a run of the task starts, they tell afterwards what the run
    /// did to them (see [`told`]).
    #[must_use]
    pub fn scanned(&self, now: &mut Now<'_>) -> Self {
        let files: BTreeMap<RelativePathBuf, Owned> = self
            .files
            .iter()
            .filter(|(path, owned)| now.stamp(path) == Some(owned.stamp))
            .map(|(path, owned)| (path.clone(), *owned))
            .collect();
        let state = self
            .state
            .iter()
            .filter(|(path, _)| !now.is_gone(path))
            .map(|(path, entry)| (path.clone(), *entry))
            .collect();
        let whole = self.whole && files.len() == self.files.len();
        Self { files, state, whole }
    }

    /// [`Self::scanned`], from a look at the files under `root`.
    #[must_use]
    pub fn intact(&self, root: &AbsolutePath) -> Self {
        self.scanned(&mut Now::new(root))
    }

    /// The record as the scan before a run finds it, from what `now` finds:
    /// every entry, with what is at its path.
    #[must_use]
    pub fn before(&self, now: &mut Now<'_>) -> Before {
        let mut held = |path: &RelativePathBuf, stamp: Stamp, id: Option<FileId>| {
            let was = if now.stamp(path) == Some(stamp) {
                Was::AsRecorded
            } else if now.is_gone(path) {
                Was::Gone
            } else {
                Was::Changed
            };
            (path.clone(), Held { was, id })
        };
        Before {
            whole: self.whole,
            files: self
                .files
                .iter()
                .map(|(path, owned)| held(path, owned.stamp, owned.id))
                .collect(),
            state: self
                .state
                .iter()
                .map(|(path, entry)| held(path, entry.stamp, entry.id))
                .collect(),
        }
    }

    /// Whether `now` finds one of the owned files as recorded.
    #[must_use]
    pub fn has_intact_file(&self, now: &mut Now<'_>) -> bool {
        self.files.iter().any(|(path, owned)| now.stamp(path) == Some(owned.stamp))
    }

    /// The record without the entries of the paths `removed`, whose files a
    /// hit removed. A record that loses an owned file is no longer whole.
    #[must_use]
    pub fn without(mut self, removed: &[RelativePathBuf]) -> Self {
        for path in removed {
            self.whole &= self.files.remove(path).is_none();
            self.state.remove(path);
        }
        self
    }

    /// [`Self::after_run_at`] for a run whose state isn't classified, from
    /// a look at the files under `root`.
    #[must_use]
    pub fn after_run(
        &self,
        filter: &OutputFilter<'_>,
        run: &FinishedRun<'_>,
        root: &AbsolutePath,
    ) -> Self {
        self.after_run_at(filter, run, None, &mut Now::new(root))
    }

    /// What the configuration's record holds after a run of it left `run`,
    /// whatever the run's exit status, from what `now` finds.
    ///
    /// It owns the files it owned that are unchanged, each with its mark,
    /// and the files the run wrote, as they are now and marked with whether
    /// the run failed. Of the files the run also read, it owns the ones it
    /// owned before and the ones that `classified` tells are outputs (see
    /// [`Classified::is_output`]): another one may be a source file that
    /// the run edited in place. So a file that a failed run wrote keeps its
    /// mark until a successful run writes it again, and a file that was
    /// there before a hit is the cache's once a run writes it. The archive
    /// of a successful run's result holds the files without the mark (see
    /// [`Self::archived`]), and the result names the others (see
    /// [`Self::left_in_place`]).
    ///
    /// Its state entries are the run's: `classified` tells which files the
    /// run made and which carried state into it, and whether the record is
    /// whole. An entry of an earlier run that this run didn't read lapses.
    /// Without `classified`, for a task with inferred outputs, tracking
    /// didn't record the run in full: the record isn't whole, and keeps the
    /// state entries whose files are as recorded. A task without inferred
    /// outputs has no state entry, and its record is whole.
    #[must_use]
    pub fn after_run_at(
        &self,
        filter: &OutputFilter<'_>,
        run: &FinishedRun<'_>,
        classified: Option<&Classified>,
        now: &mut Now<'_>,
    ) -> Self {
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
                    files.insert(path.clone(), Owned { stamp, mark, id: now.id(path) });
                }
            }
        }
        if let Some((written, read)) = run.tracked {
            for path in written {
                // A file the task read and wrote may be a source file it
                // edits in place, unless the configuration made it earlier,
                // the run made it, or an owner vouches for it.
                if read.contains(path)
                    && !self.files.contains_key(path)
                    && !classified.is_some_and(|classified| classified.is_output(path))
                {
                    continue;
                }
                if let Some(stamp) = now.stamp(path) {
                    files.insert(path.clone(), Owned { stamp, mark, id: now.id(path) });
                }
            }
        }
        let (state, whole) = match (run.accesses, classified) {
            (Accesses::NotInferred, _) => (BTreeMap::new(), true),
            (_, Some(classified)) => {
                let made = classified.made.iter().map(|path| (path, false));
                let carried = classified.state.iter().map(|path| (path, true));
                let state = made
                    .chain(carried)
                    .filter_map(|(path, carried)| {
                        let entry =
                            StateEntry { stamp: now.stamp(path)?, id: now.id(path), carried };
                        Some((path.clone(), entry))
                    })
                    .collect();
                (state, classified.whole)
            }
            (_, None) => {
                let state = self
                    .state
                    .iter()
                    .filter(|(path, entry)| now.stamp(path) == Some(entry.stamp))
                    .map(|(path, entry)| (path.clone(), *entry))
                    .collect();
                (state, false)
            }
        };
        Self { files, state, whole }
    }

    /// [`Self::begin_restore_at`], from a look at the files under `root`.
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
        self.begin_restore_at(siblings, filter, archive_files, result, &mut Now::new(root))
    }

    /// Start a restore of `result`, a result of the configuration whose
    /// archive holds `archive_files`: remove the files that
    /// [`Self::plan_restore_at`] names, then the folders this leaves empty.
    ///
    /// # Errors
    ///
    /// Returns an error if a file can't be removed.
    pub fn begin_restore_at(
        &self,
        siblings: &[&Self],
        filter: &OutputFilter<'_>,
        archive_files: &[RelativePathBuf],
        result: RestoredResult<'_>,
        now: &mut Now<'_>,
    ) -> anyhow::Result<Restoring> {
        let restoring = self.plan_restore_at(siblings, filter, archive_files, result, now);
        remove_files(now.root(), restoring.removed())?;
        Ok(restoring)
    }

    /// What a restore of `result` does, without changing a file: `result`
    /// is a result of the configuration whose archive holds
    /// `archive_files`, and `now` tells what is in the tree.
    ///
    /// The restore removes the recorded files of the configuration and of
    /// its `siblings` that the result's run removed (see [`judge`]) and
    /// that the archive doesn't hold (see [`Restoring::removed`]). Every
    /// other file stays, and a restore of a result that is bound to its
    /// tree removes nothing.
    #[must_use]
    pub fn plan_restore_at(
        &self,
        siblings: &[&Self],
        filter: &OutputFilter<'_>,
        archive_files: &[RelativePathBuf],
        result: RestoredResult<'_>,
        now: &mut Now<'_>,
    ) -> Restoring {
        // Unpacking skips a name that leaves the workspace, and a file out
        // there is never a configuration's, whatever a downloaded result
        // lists.
        let archive_files: Vec<RelativePathBuf> =
            archive_files.iter().filter(|path| stays_inside(path)).cloned().collect();
        // A file that is there, at a path where no configuration of the
        // task has a claim, may be someone else's. It stays so though the
        // restore overwrites it.
        let mut found = FxHashSet::default();
        for path in &archive_files {
            let claimed = iter::once(self)
                .chain(siblings.iter().copied())
                .any(|outputs| outputs.claims(path, now));
            if !claimed && now.stamp(path).is_some() {
                found.insert(path.clone());
            }
        }
        let in_archive: FxHashSet<&RelativePathBuf> = archive_files.iter().collect();
        // The lookup found each of these files with the content the result
        // names. The result's run left them where they were, and so does
        // the restore.
        let named: FxHashSet<&RelativePathBuf> = result
            .left_in_place
            .keys()
            .filter(|path| stays_inside(path) && filter.takes(path) && !in_archive.contains(path))
            .collect();
        let records: Vec<&Self> = iter::once(self).chain(siblings.iter().copied()).collect();
        let judged =
            judge(&records, filter, &result, |path, owned| now.stamp(path) == Some(owned.stamp));
        let removed =
            judged.removes.iter().filter(|path| !in_archive.contains(*path)).copied().cloned();
        let removed = removed.collect();
        // The restore only checked the files left in place, which gives the
        // configuration no claim to them. The entries its record holds for
        // them already stay, and so do the entries of the files that the
        // result's run left: the restore leaves them too. A file that the
        // result says nothing about stays with its entry, though a lookup
        // takes no such result. Next to a bound result, whose restore
        // leaves the configuration's files where they are, every entry
        // stays.
        let stays = |path: &RelativePathBuf| {
            result.bound
                || named.contains(path)
                || judged.keeps.contains(path)
                || judged.unsettled.contains(path)
        };
        let kept = self
            .files
            .iter()
            .filter(|(path, _)| !in_archive.contains(path) && stays(path))
            .map(|(path, owned)| (path.clone(), *owned))
            .collect();
        Restoring {
            removed,
            archive_files,
            found,
            kept,
            state: self.state.clone(),
            result_state: result.state.keys().filter(|path| stays_inside(path)).cloned().collect(),
            left_in_place: result.left_in_place.keys().cloned().collect(),
            bound: result.bound,
        }
    }

    /// Whether the record gives the cache a claim to the path `path`: the
    /// configuration owns a file there that a run wrote or a hit made,
    /// changed since or not, or a run of it made the file that `now` finds
    /// there.
    fn claims(&self, path: &RelativePathBuf, now: &mut Now<'_>) -> bool {
        self.files.get(path).is_some_and(|owned| owned.mark != Mark::Found)
            || self
                .state
                .get(path)
                .is_some_and(|entry| !entry.carried && now.stamp(path) == Some(entry.stamp))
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
    /// What the result's run did to the recorded files it found, by folder
    /// and by file (see [`told`]).
    pub told: &'a Told,
    /// The files that carried state into the result's run (see
    /// [`super::state`]).
    pub state: &'a BTreeMap<RelativePathBuf, StateFile>,
    /// Whether the result is bound to the tree of its run.
    pub bound: bool,
}

/// What a run did to one recorded file.
#[derive(Debug, Clone, Copy, PartialEq, Eq, SchemaWrite, SchemaRead, Serialize)]
pub enum Fate {
    /// No file was at its path once the run was done.
    Removed,
    /// It was as recorded once the run was done.
    Left,
}

/// What a finished run did to the recorded files it found: the files that
/// the configurations of its task owned, its own configuration's too, each
/// as recorded when the run started. A result keeps it, and a hit of the
/// result does the same to the recorded files it finds.
#[derive(Debug, Clone, Default, PartialEq, Eq, SchemaWrite, SchemaRead, Serialize)]
pub struct Told {
    /// The folders that the run emptied: it removed at least one recorded
    /// file directly in the folder, left no file as the folder held it
    /// before, and either listed the folder, removed it, or made it anew.
    /// The empty folder is the workspace root. What a run did in a folder
    /// says nothing about the folders below it.
    pub emptied: BTreeSet<RelativePathBuf>,
    /// What the run did to a recorded file in a folder that it didn't
    /// empty. A file that the run left tells about that file alone: the
    /// run may still remove another one by its name.
    pub files: BTreeMap<RelativePathBuf, Fate>,
}

impl Told {
    /// Whether the run met no recorded file that it removed or left.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.emptied.is_empty() && self.files.is_empty()
    }

    /// Drop the notes that a hit has no use for: a file that the run left
    /// and that the result's archive holds, as `archived` tells, is
    /// overwritten by the hit.
    #[must_use]
    pub fn without_archived(mut self, archived: impl Fn(&RelativePathBuf) -> bool) -> Self {
        self.files.retain(|path, fate| *fate != Fate::Left || !archived(path));
        self
    }
}

/// The files directly in each folder that directly holds a file of a
/// record, as a listing before a run found them: a folder that the run
/// emptied holds none of them as it was.
#[derive(Debug, Default)]
pub struct Listing(FxHashMap<RelativePathBuf, Vec<(RelativePathBuf, Stamp)>>);

impl Listing {
    /// List the folders that directly hold a file of `records`, from what
    /// `now` finds. A folder that can't be read in full isn't listed, and
    /// no run is then seen to empty it.
    #[must_use]
    pub fn of<'a>(now: &mut Now<'_>, records: impl IntoIterator<Item = &'a OwnedOutputs>) -> Self {
        let mut listing: FxHashMap<RelativePathBuf, Option<Vec<(RelativePathBuf, Stamp)>>> =
            FxHashMap::default();
        for path in records.into_iter().flat_map(|outputs| outputs.files.keys()) {
            let Some(folder) = path.parent() else { continue };
            if !listing.contains_key(folder) {
                let folder = folder.to_relative_path_buf();
                let files = files_in(now, &folder);
                listing.insert(folder, files);
            }
        }
        Self(listing.into_iter().filter_map(|(folder, files)| Some((folder, files?))).collect())
    }
}

/// The files and links directly in `folder`, each with its stamp. `None` if
/// the folder can't be read, or holds a name that no path can spell.
fn files_in(now: &mut Now<'_>, folder: &RelativePathBuf) -> Option<Vec<(RelativePathBuf, Stamp)>> {
    let mut files = Vec::new();
    for entry in std::fs::read_dir(now.root().join(folder.as_str()).as_path()).ok()? {
        let name = entry.ok()?.file_name();
        let path = folder.join(RelativePathBuf::new(name.to_str()?).ok()?);
        if let Some(stamp) = now.stamp(&path) {
            files.push((path, stamp));
        }
    }
    Some(files)
}

/// What a finished run did to the recorded files it found, from what `now`
/// finds once it is done. `recorded` are the records of the task's
/// configurations as the scan before the run left them (see
/// [`OwnedOutputs::scanned`]), `listing` what the folders of their files
/// held then, and `run` tells which folders the run listed and when it
/// started.
///
/// A recorded file that `filter` takes, and that wasn't there before a hit
/// restored it, is left when it is still as recorded, and removed when no
/// file is at its path: nothing is there, or a folder took its place. One
/// that the run wrote again tells nothing.
///
/// The run emptied a folder when it removed at least one recorded file
/// directly in it, no file that `listing` found in the folder is still as
/// it was, and the run listed the folder, or the folder is gone, or it or a
/// folder above it inside the workspace was made after the run's reference
/// time. A tool that empties a folder lists it or removes it whole. One
/// that removes a single file by name does neither. In every other folder
/// each removed and each left file is named: a file that the run left
/// stands for itself alone, because a tool may remove a file by a name
/// that no file had during the run.
#[must_use]
pub fn told<'a>(
    now: &mut Now<'_>,
    recorded: impl IntoIterator<Item = &'a OwnedOutputs>,
    filter: &OutputFilter<'_>,
    listing: &Listing,
    run: &FinishedRun<'_>,
) -> Told {
    let mut folders: BTreeMap<&str, (Vec<&RelativePathBuf>, Vec<&RelativePathBuf>)> =
        BTreeMap::new();
    let mut looked: FxHashSet<&RelativePathBuf> = FxHashSet::default();
    for (path, owned) in recorded.into_iter().flat_map(|outputs| &outputs.files) {
        let Some(folder) = path.parent() else { continue };
        if owned.mark == Mark::Found || !filter.takes(path) || !looked.insert(path) {
            continue;
        }
        let (removed, left) = folders.entry(folder.as_str()).or_default();
        if now.stamp(path) == Some(owned.stamp) {
            left.push(path);
        } else if now.holds_no_file(path) {
            removed.push(path);
        }
    }
    let mut told = Told::default();
    for (folder, (removed, left)) in folders {
        let Ok(folder) = RelativePathBuf::new(folder) else { continue };
        if left.is_empty() && !removed.is_empty() && emptied(now, &folder, listing, run) {
            told.emptied.insert(folder);
            continue;
        }
        told.files.extend(removed.into_iter().map(|path| (path.clone(), Fate::Removed)));
        told.files.extend(left.into_iter().map(|path| (path.clone(), Fate::Left)));
    }
    told
}

/// Whether the run `run` emptied `folder`, where it removed a recorded
/// file: `now` finds none of the files that `listing` found there as it
/// was, and the run listed the folder, or removed it, or made it or a
/// folder above it anew.
fn emptied(
    now: &mut Now<'_>,
    folder: &RelativePathBuf,
    listing: &Listing,
    run: &FinishedRun<'_>,
) -> bool {
    let Some(before) = listing.0.get(folder) else { return false };
    if before.iter().any(|(path, stamp)| now.stamp(path) == Some(*stamp)) {
        return false;
    }
    if run.listed.is_some_and(|listed| listed.contains(folder)) {
        return true;
    }
    // The workspace root is neither removed nor made by a run in it.
    if folder.as_str().is_empty() {
        return false;
    }
    if now.is_gone(folder) {
        return true;
    }
    let root = now.root();
    run.reference.is_some_and(|reference| {
        iter::successors(Some(folder.as_relative_path()), |folder| folder.parent())
            .take_while(|folder| !folder.as_str().is_empty())
            .any(|folder| reference.precedes(&root.join(folder.as_str())))
    })
}

/// How the notes of a result settle the recorded files that a hit of it
/// finds in the tree.
#[derive(Default)]
struct Judged<'a> {
    /// The result's run removed them, so the hit does.
    removes: BTreeSet<&'a RelativePathBuf>,
    /// The result's run left them, so the hit does.
    keeps: BTreeSet<&'a RelativePathBuf>,
    /// The result's run tells nothing about them.
    unsettled: BTreeSet<&'a RelativePathBuf>,
}

/// Settle the recorded files of `records` by the notes of `result` (see
/// [`told`]). `records` are the records of the result's configuration and of
/// its siblings, and `as_recorded` tells whether a file of one is still as
/// its owner left it: only such a file is recorded.
///
/// A file that was there before a hit restored it, one that `filter` doesn't
/// take, and one that the result names as an input or as left in place
/// aren't settled: no hit removes them. A result that is bound to its tree
/// settles none, because its hit removes nothing.
///
/// For each other file, the note for the file itself decides, then the note
/// for its folder. Whether the result's archive holds a file is the
/// caller's to tell: the hit overwrites that one.
fn judge<'a>(
    records: &[&'a OwnedOutputs],
    filter: &OutputFilter<'_>,
    result: &RestoredResult<'_>,
    mut as_recorded: impl FnMut(&RelativePathBuf, &Owned) -> bool,
) -> Judged<'a> {
    let mut judged = Judged::default();
    if result.bound {
        return judged;
    }
    let emptied: FxHashSet<&str> =
        result.told.emptied.iter().map(|folder| folder.as_str()).collect();
    for (path, owned) in records.iter().flat_map(|outputs| &outputs.files) {
        if owned.mark == Mark::Found
            || !filter.takes(path)
            || (result.is_input)(path)
            || result.left_in_place.contains_key(path)
            || !as_recorded(path, owned)
        {
            continue;
        }
        let in_emptied = path.parent().is_some_and(|folder| emptied.contains(folder.as_str()));
        let settled = match result.told.files.get(path) {
            Some(Fate::Left) => &mut judged.keeps,
            Some(Fate::Removed) => &mut judged.removes,
            None if in_emptied => &mut judged.removes,
            None => &mut judged.unsettled,
        };
        settled.insert(path);
    }
    judged
}

/// The folder that keeps a lookup from taking `result`, if one does: the
/// folder of a recorded file that the result's archive doesn't hold and
/// that the result's run tells nothing about (see [`judge`]). The run met no
/// such file, so nothing shows whether a run in the result's state removes
/// it or leaves it. The task runs next to the file instead, and its result,
/// stored under the same key, tells.
///
/// `records` are the records of the result's configuration and of its
/// siblings as a scan left them (see [`OwnedOutputs::scanned`]).
/// `archive_files` lists the files of the result's archive, as the result
/// names them.
#[must_use]
pub fn unsettled_folder(
    records: &[&OwnedOutputs],
    filter: &OutputFilter<'_>,
    result: RestoredResult<'_>,
    archive_files: &[RelativePathBuf],
) -> Option<RelativePathBuf> {
    let judged = judge(records, filter, &result, |_, _| true);
    if judged.unsettled.is_empty() {
        return None;
    }
    let in_archive: FxHashSet<&RelativePathBuf> = archive_files.iter().collect();
    judged
        .unsettled
        .into_iter()
        .find(|path| !in_archive.contains(path))
        .and_then(|path| path.parent())
        .map(RelativePath::to_relative_path_buf)
}

/// Whether a hit of `result` removes a file: a recorded file that the
/// result's run removed (see [`judge`]) and that the result's archive
/// doesn't hold, as [`OwnedOutputs::plan_restore_at`] names them. A lookup
/// tells from it, without changing a file, that a hit which restores no
/// file still writes to the tree. A hit of a result that is bound to its
/// tree removes nothing.
///
/// `records` are the records of the result's configuration and of its
/// siblings as a scan left them (see [`OwnedOutputs::scanned`]).
/// `archive_files` lists the files of the result's archive, as the result
/// names them.
#[must_use]
pub fn removes_any(
    records: &[&OwnedOutputs],
    filter: &OutputFilter<'_>,
    result: RestoredResult<'_>,
    archive_files: &[RelativePathBuf],
) -> bool {
    let judged = judge(records, filter, &result, |_, _| true);
    if judged.removes.is_empty() {
        return false;
    }
    let in_archive: FxHashSet<&RelativePathBuf> = archive_files.iter().collect();
    judged.removes.into_iter().any(|path| !in_archive.contains(path))
}

/// Whether `path` names something under the root it is relative to.
fn stays_inside(path: &RelativePathBuf) -> bool {
    !path.as_str().split('/').any(|part| part == "..")
}

/// The files under a workspace root as they are at one time, each looked at
/// once however many records name it.
#[derive(Debug)]
pub struct Now<'a> {
    root: &'a AbsolutePath,
    seen: FxHashMap<RelativePathBuf, Looked>,
}

impl<'a> Now<'a> {
    #[must_use]
    pub fn new(root: &'a AbsolutePath) -> Self {
        Self { root, seen: FxHashMap::default() }
    }

    /// The workspace root.
    #[must_use]
    pub const fn root(&self) -> &'a AbsolutePath {
        self.root
    }

    fn look(&mut self, path: &RelativePathBuf) -> Looked {
        if let Some(looked) = self.seen.get(path) {
            return *looked;
        }
        let looked = Looked::at(&self.root.join(path.as_str()));
        self.seen.insert(path.clone(), looked);
        looked
    }

    /// The stamp of the file or link at `path` (see [`Stamp::of`]).
    pub fn stamp(&mut self, path: &RelativePathBuf) -> Option<Stamp> {
        self.look(path).stamp
    }

    /// The id of the file or link at `path`, where the platform tells.
    pub fn id(&mut self, path: &RelativePathBuf) -> Option<FileId> {
        let looked = self.look(path);
        looked.stamp?;
        if looked.id.is_some() {
            return looked.id;
        }
        // The look didn't give the id: it takes a call of its own.
        let id = FileId::of(&self.root.join(path.as_str()));
        if let Some(seen) = self.seen.get_mut(path) {
            seen.id = id;
        }
        id
    }

    /// Whether nothing is at `path`: no file, link or folder.
    fn is_gone(&mut self, path: &RelativePathBuf) -> bool {
        self.look(path).gone
    }

    /// Whether no file or link is at `path`: nothing is there, or a folder
    /// is.
    fn holds_no_file(&mut self, path: &RelativePathBuf) -> bool {
        let looked = self.look(path);
        looked.gone || looked.folder
    }
}

/// A restore, planned or begun: what it removes before it unpacks, and what
/// tells the record it leaves.
#[derive(Debug)]
pub struct Restoring {
    archive_files: Vec<RelativePathBuf>,
    /// The archive's files that were there before the restore and weren't
    /// the cache's.
    found: FxHashSet<RelativePathBuf>,
    /// The entries of the configuration's record that stay if their files
    /// are still as recorded: those for the files the result names as left
    /// in place and for the files the result's run left, or every one that
    /// the archive lacks next to a bound result.
    kept: Vec<(RelativePathBuf, Owned)>,
    /// The files the restore removes before it unpacks, sorted.
    removed: Vec<RelativePathBuf>,
    /// The state entries of the configuration's record.
    state: BTreeMap<RelativePathBuf, StateEntry>,
    /// The paths of the result's state files.
    result_state: Vec<RelativePathBuf>,
    /// The paths of the files the result's run left in place.
    left_in_place: Vec<RelativePathBuf>,
    /// Whether the result is bound to the tree of its run.
    bound: bool,
}

impl Restoring {
    /// The recorded files that the restore removes before it unpacks,
    /// sorted: the ones the result's run removed and its archive doesn't
    /// hold.
    #[must_use]
    pub fn removed(&self) -> &[RelativePathBuf] {
        &self.removed
    }

    /// What the configuration's record holds once the archive is unpacked
    /// under `root`.
    ///
    /// It owns the archive's files, as the restore left them, and the files
    /// it owned before that the restore left alone and that are still as
    /// recorded, each with the entry it had. Its state entries are the ones
    /// it had whose file the archive restored or is still as recorded, and
    /// the result's state files that are there now: each carried something
    /// into the result's run. The record is whole after a hit of a whole
    /// result that names no file as left in place without the record
    /// holding it.
    #[must_use]
    pub fn finish(self, root: &AbsolutePath) -> OwnedOutputs {
        let Self {
            archive_files,
            found,
            kept,
            removed: _,
            state,
            result_state,
            left_in_place,
            bound,
        } = self;
        let mut now = Now::new(root);
        let mut files: BTreeMap<RelativePathBuf, Owned> =
            kept.into_iter().filter(|(path, owned)| now.stamp(path) == Some(owned.stamp)).collect();
        let restored: FxHashSet<&RelativePathBuf> = archive_files.iter().collect();
        let mut next_state = BTreeMap::new();
        for (path, entry) in state {
            let Some(stamp) = now.stamp(&path) else { continue };
            if restored.contains(&path) {
                next_state.insert(path.clone(), StateEntry { stamp, id: now.id(&path), ..entry });
            } else if stamp == entry.stamp {
                next_state.insert(path, entry);
            }
        }
        for path in result_state {
            if let Some(stamp) = now.stamp(&path) {
                let entry = StateEntry { stamp, id: now.id(&path), carried: true };
                next_state.insert(path, entry);
            }
        }
        for path in &archive_files {
            let mark = if found.contains(path) { Mark::Found } else { Mark::Made };
            if let Some(stamp) = now.stamp(path) {
                files.insert(path.clone(), Owned { stamp, mark, id: now.id(path) });
            }
        }
        let whole = !bound && left_in_place.iter().all(|path| files.contains_key(path));
        OwnedOutputs { files, state: next_state, whole }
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
            .map(|(path, stamp)| (path, Owned { stamp, mark: Mark::Made, id: None }))
            .collect();
        OwnedOutputs { files, ..OwnedOutputs::default() }
    }

    fn names(owned: &OwnedOutputs) -> Vec<&str> {
        owned.files.keys().map(|path| path.as_str()).collect()
    }

    /// `outputs` without which file each entry names: a restore makes each
    /// file of its archive anew.
    fn without_ids(mut outputs: OwnedOutputs) -> OwnedOutputs {
        for owned in outputs.files.values_mut() {
            owned.id = None;
        }
        for entry in outputs.state.values_mut() {
            entry.id = None;
        }
        outputs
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
    /// run left in place, whose run did `told` to the recorded files it
    /// found, and that names `state` as its state files.
    struct Result {
        archive_files: Vec<RelativePathBuf>,
        input: Option<RelativePathBuf>,
        left_in_place: BTreeMap<RelativePathBuf, u64>,
        told: Told,
        state: BTreeMap<RelativePathBuf, StateFile>,
        bound: bool,
    }

    impl Result {
        fn of(archive_files: &[&str]) -> Self {
            Self {
                archive_files: archive_files.iter().copied().map(rel).collect(),
                input: None,
                left_in_place: BTreeMap::new(),
                told: Told::default(),
                state: BTreeMap::new(),
                bound: false,
            }
        }

        /// The result of a run that carried the state files `state` in.
        fn with_state(self, state: &[&str]) -> Self {
            let file = StateFile { hash: Some(0), archived: false };
            Self { state: state.iter().map(|path| (rel(path), file)).collect(), ..self }
        }

        /// A result that is bound to the tree of its run.
        fn bound(self) -> Self {
            Self { bound: true, ..self }
        }

        fn with_input(self, input: &str) -> Self {
            Self { input: Some(rel(input)), ..self }
        }

        fn leaving(self, left_in_place: &[&str]) -> Self {
            let left_in_place = left_in_place.iter().map(|path| (rel(path), 0)).collect();
            Self { left_in_place, ..self }
        }

        /// The result of a run that emptied `folder`.
        fn emptied(mut self, folder: &str) -> Self {
            self.told.emptied.insert(rel(folder));
            self
        }

        /// The result of a run that did `fate` to the file `path`.
        fn fate(mut self, path: &str, fate: Fate) -> Self {
            self.told.files.insert(rel(path), fate);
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
        /// the files of `records` that are as recorded under `root`:
        /// the records of the result's configuration and of its siblings.
        fn unsettled_folder(
            &self,
            records: &[OwnedOutputs],
            config: &ResolvedGlobConfig,
            root: &AbsolutePath,
        ) -> Option<RelativePathBuf> {
            let filter = OutputFilter::new(config).unwrap();
            let intact: Vec<OwnedOutputs> =
                records.iter().map(|outputs| outputs.intact(root)).collect();
            let intact: Vec<&OwnedOutputs> = intact.iter().collect();
            let is_input = self.is_input();
            unsettled_folder(&intact, &filter, self.says(&is_input), &self.archive_files)
        }

        /// Whether a hit of the result removes a file next to the files of
        /// `records` that are as recorded under `root`: the records of the
        /// result's configuration and of its siblings.
        fn removes_any(
            &self,
            records: &[OwnedOutputs],
            config: &ResolvedGlobConfig,
            root: &AbsolutePath,
        ) -> bool {
            let filter = OutputFilter::new(config).unwrap();
            let intact: Vec<OwnedOutputs> =
                records.iter().map(|outputs| outputs.intact(root)).collect();
            let intact: Vec<&OwnedOutputs> = intact.iter().collect();
            let is_input = self.is_input();
            removes_any(&intact, &filter, self.says(&is_input), &self.archive_files)
        }

        fn is_input(&self) -> impl Fn(&RelativePathBuf) -> bool + '_ {
            |path| self.input.as_ref() == Some(path)
        }

        fn says<'a>(
            &'a self,
            is_input: &'a dyn Fn(&RelativePathBuf) -> bool,
        ) -> RestoredResult<'a> {
            RestoredResult {
                is_input,
                left_in_place: &self.left_in_place,
                told: &self.told,
                state: &self.state,
                bound: self.bound,
            }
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
        let stored = archive::create_output_archive(from, &files, &[], &archive_path).unwrap();
        let listed: Vec<&str> = stored.iter().map(|path| path.as_str()).collect();
        let restoring = Result::of(&listed).begin(previous, siblings, config, root);
        archive::extract_output_archive(root, &archive_path, &stored).unwrap();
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
        let result = Result::of(&["dist/b.js"]).emptied("dist").leaving(&[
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

        // A later hit of a result that names none of them, and whose run
        // removed the two that the configuration owns, removes those and
        // leaves the files it only checked.
        Result::of(&["dist/b.js"])
            .fate("dist/a.js", Fate::Removed)
            .fate("dist/made.js", Fate::Removed)
            .begin(&next, &siblings, &config, &root);
        let expected = ["b.js", "copied.js", "edited.js", "skipped.js", "theirs.js"];
        assert_eq!(listed(&root, "dist"), expected.map(Str::from).into());
    }

    /// A failed run leaves a file that the result of the earlier run knows
    /// nothing of. A lookup refuses that result there, and a result whose
    /// run cleaned the folder removes the file.
    #[test]
    fn a_restore_removes_what_a_failed_run_wrote_where_its_run_cleaned() {
        let (_tmp, root) = workspace();
        let config = config(true, &[], &[]);
        write(&root, "tmp/done.txt", "done", 50);
        let first = tracked_run(&root, &OwnedOutputs::default(), &config, &["tmp/done.txt"], false);
        // The failed run cleans `tmp`, then writes a file.
        fs::remove_file(root.join("tmp/done.txt")).unwrap();
        write(&root, "tmp/b.txt", "b", 10);
        let failed = tracked_run(&root, &first, &config, &["tmp/b.txt"], true);
        assert_eq!(names(&failed), ["tmp/b.txt"]);

        let records = std::slice::from_ref(&failed);
        let earlier = Result::of(&["tmp/done.txt"]);
        assert_eq!(earlier.unsettled_folder(records, &config, &root), Some(rel("tmp")));
        assert!(earlier.begin(&failed, &[], &config, &root).removed().is_empty());

        let cleaning = earlier.emptied("tmp");
        assert_eq!(cleaning.unsettled_folder(records, &config, &root), None);
        cleaning.begin(&failed, &[], &config, &root);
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

    /// The owned files that a restore removes from the folders its result's
    /// run cleaned, and what stays in `dist`.
    #[test]
    fn a_restore_removes_the_owned_files_its_run_removed_and_its_archive_lacks() {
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

        let result = Result::of(&["dist/archived.js"]).with_input("dist/input.js");
        // A result that tells nothing about the files removes none.
        assert!(result.begin(&previous, &[], &config, &root).removed().is_empty());
        let result = result.emptied("dist").emptied("dist/deep/only").emptied("dist/shared");
        let restoring = result.begin(&previous, &[], &config, &root);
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
        let result = Result::of(&[]).emptied("dist").emptied("lib");
        result.begin(&previous, &[], &config, &root);
        assert!(!root.join("dist").as_path().exists());
        assert!(root.join("lib/b.js").as_path().exists());
    }

    /// A run that makes a folder where a recorded file was removed the file,
    /// and so did one that makes a file where a folder of recorded files
    /// was. A hit of its result removes them, which makes room for what its
    /// archive holds at those paths.
    #[test]
    fn a_restore_makes_room_for_a_path_of_another_kind() {
        let (_tmp, root) = workspace();
        let config = config(true, &[], &[]);
        let before = |root: &AbsolutePath| {
            write(root, "dist/entry", "file", 50);
            write(root, "dist/pages/index.js", "x", 50);
            owned(root, &["dist/entry", "dist/pages/index.js"])
        };
        let previous = before(&root);
        let told = told_by(&root, &[&previous], None, None, || {
            fs::remove_dir_all(root.join("dist")).unwrap();
            write(&root, "dist/entry/index.js", "y", 30);
            write(&root, "dist/pages", "file", 30);
        });
        let removed = ["dist/entry", "dist/pages/index.js"].map(|path| (rel(path), Fate::Removed));
        assert_eq!(told, Told { emptied: BTreeSet::new(), files: removed.into() });

        // The tree of that run is the archive, and another tree holds what
        // the run started from.
        let files = ["dist/entry/index.js", "dist/pages"];
        let archive_path = root.join("outputs.tar.zst");
        let stored =
            archive::create_output_archive(&root, &files.map(rel), &[], &archive_path).unwrap();
        let (_other, other) = workspace();
        let previous = before(&other);
        let result = Result { told, ..Result::of(&files) };
        let restoring = result.begin(&previous, &[], &config, &other);
        assert_eq!(restoring.removed(), [rel("dist/entry"), rel("dist/pages/index.js")]);
        archive::extract_output_archive(&other, &archive_path, &stored).unwrap();
        assert_eq!(names(&restoring.finish(&other)), files);
        assert_eq!(fs::read_to_string(other.join("dist/entry/index.js")).unwrap(), "y");
        assert_eq!(fs::read_to_string(other.join("dist/pages")).unwrap(), "file");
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

        // Restoring the same result again writes each file anew, and
        // changes nothing else: the found file stays found.
        let again = restore_next_to(&next, &siblings, &config, &cached, &files, &root);
        assert_eq!(without_ids(again), without_ids(next));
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

        // A hit of a result whose run cleaned `dist` removes `b.js`, which
        // a run made, and leaves the found ones. So does the hit of a
        // sibling's result, and no lookup refuses a result over them.
        let cleaning = Result::of(&[]).emptied("dist");
        cleaning.begin(&built, &[], &config, &root);
        assert_eq!(listed(&root, "dist"), ["a.js", "c.js"].map(Str::from).into());
        cleaning.begin(&OwnedOutputs::default(), std::slice::from_ref(&built), &config, &root);
        assert_eq!(listed(&root, "dist"), ["a.js", "c.js"].map(Str::from).into());
        let beside = Result::of(&["dist/d.js"]);
        assert_eq!(beside.unsettled_folder(std::slice::from_ref(&built), &config, &root), None);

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

    /// A hit removes a sibling's file directly in a folder that the run of
    /// its result cleaned, and one that the result names as removed, each
    /// only while the file is as the sibling left it.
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

        // A result whose run emptied no folder leaves every file, and so
        // does one that names a file as left.
        let of = || Result::of(&["out/a.txt", "out/index.txt"]).with_input("out/input.txt");
        of().begin(&OwnedOutputs::default(), &outputs, &config, &root);
        assert_eq!(listed(&root, "out").len(), 7);
        let leaving = of().fate("out/b.txt", Fate::Left);
        leaving.begin(&OwnedOutputs::default(), &outputs, &config, &root);
        assert_eq!(listed(&root, "out").len(), 7);

        let result = of().emptied("out").fate("out2/e.txt", Fate::Removed);
        let restoring = result.begin(&OwnedOutputs::default(), &outputs, &config, &root);
        // `out/b.txt` and `out/f.txt` went, the files of both siblings, and
        // the one file that the result names. What stays in `out`: the
        // archive's file, the changed one, the input, the one the `output`
        // config doesn't take, and the folder below, where the run may have
        // removed nothing.
        let expected = ["changed.txt", "index.txt", "input.txt", "keep.txt", "sub"].map(Str::from);
        assert_eq!(listed(&root, "out"), expected.into());
        assert_eq!(restoring.removed(), ["out/b.txt", "out/f.txt", "out2/e.txt"].map(rel));
        for kept in ["out/sub/c.txt", "outside/d.txt", "top.txt"] {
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
        let result = Result::of(&[]).emptied("");
        result.begin(&OwnedOutputs::default(), &siblings, &config, &root);
        assert!(!root.join("top.txt").as_path().exists());
        assert!(root.join("dist/a.txt").as_path().exists());
    }

    /// The run of a result may have met no recorded file at a path where one
    /// is now. A lookup refuses the result next to such a file, in whatever
    /// folder it is, unless the result's archive holds the file.
    #[test]
    fn a_lookup_refuses_a_result_that_tells_nothing_of_a_recorded_file() {
        let (_tmp, root) = workspace();
        let config = config(true, &[], &["out/keep.txt"]);
        let theirs = [
            "out/b.txt",
            "out/index.txt",
            "out/input.txt",
            "out/left.txt",
            "out/keep.txt",
            "out/sub/c.txt",
        ];
        for path in theirs {
            write(&root, path, "sibling", 50);
        }
        let siblings = [owned(&root, &theirs)];
        let refused = |result: &Result| result.unsettled_folder(&siblings, &config, &root);
        // The files that no hit removes don't count: the ones the archive
        // overwrites, an input, one left in place, and one the `output`
        // config doesn't take. `b.txt` and `sub/c.txt` are left to settle.
        let of = |archived: &[&str]| {
            Result::of(archived).with_input("out/input.txt").leaving(&["out/left.txt"])
        };
        let archived = ["out/a.txt", "out/index.txt"];

        // The run of this result started in an empty tree. So did the run
        // of a result without an archive, and of one that writes elsewhere.
        assert_eq!(refused(&of(&archived)), Some(rel("out")));
        assert_eq!(refused(&of(&[])), Some(rel("out")));
        assert_eq!(refused(&of(&["other/a.txt"])), Some(rel("out")));
        // A folder that the run emptied settles the files directly in it,
        // and says nothing about another folder.
        assert_eq!(refused(&of(&archived).emptied("out")), Some(rel("out/sub")));
        let above = of(&archived).emptied("").emptied("out/sub");
        assert_eq!(refused(&above), Some(rel("out")));
        let both = of(&archived).emptied("out").emptied("out/sub");
        assert_eq!(refused(&both), None);
        // A note for a file settles that file alone.
        let named = of(&archived).fate("out/b.txt", Fate::Removed);
        assert_eq!(refused(&named), Some(rel("out/sub")));
        assert_eq!(refused(&named.fate("out/sub/c.txt", Fate::Left)), None);
        // An archive that holds every such file leaves none to settle, and
        // a result that is bound to its tree removes none.
        assert_eq!(refused(&of(&["out/b.txt", "out/index.txt", "out/sub/c.txt"])), None);
        assert_eq!(refused(&of(&archived).bound()), None);
        // A result that names neither the input nor the file left in place
        // has those to settle too.
        let unnamed = Result::of(&["out/b.txt", "out/index.txt", "out/left.txt", "out/sub/c.txt"]);
        assert_eq!(refused(&unnamed), Some(rel("out")));

        // A file that changed since the sibling left it is no longer the
        // sibling's, and neither is one that went.
        write(&root, "out/b.txt", "by hand", 10);
        fs::remove_file(root.join("out/sub/c.txt")).unwrap();
        assert_eq!(refused(&of(&archived)), None);
    }

    /// A recorded top-level file is directly in the workspace root.
    #[test]
    fn a_lookup_settles_a_top_level_file_by_the_workspace_root() {
        let (_tmp, root) = workspace();
        let config = config(true, &[], &[]);
        write(&root, "top.txt", "sibling", 50);
        let siblings = [owned(&root, &["top.txt"])];
        let refused = |result: &Result| result.unsettled_folder(&siblings, &config, &root);
        assert_eq!(refused(&Result::of(&["mine.txt"])), Some(rel("")));
        assert_eq!(refused(&Result::of(&["dist/mine.txt"])), Some(rel("")));
        assert_eq!(refused(&Result::of(&["dist/mine.txt"]).fate("top.txt", Fate::Left)), None);
        assert_eq!(refused(&Result::of(&["dist/mine.txt"]).emptied("")), None);
    }

    /// A recorded file is settled by what the result's run told of it, or by
    /// the archive, whose files the result names.
    #[test]
    fn a_lookup_settles_a_recorded_file_by_a_note_or_by_the_archive() {
        let (_tmp, root) = workspace();
        let config = config(true, &[], &[]);
        let filter = OutputFilter::new(&config).unwrap();
        write(&root, "out/b.txt", "sibling", 50);
        let sibling = owned(&root, &["out/b.txt"]);
        let refused = |records: &[&OwnedOutputs], result: &Result| {
            let is_input = result.is_input();
            unsettled_folder(records, &filter, result.says(&is_input), &result.archive_files)
        };

        let result = Result::of(&["out/a.txt"]);
        assert_eq!(refused(&[], &result), None);
        assert_eq!(
            refused(&[&sibling], &Result::of(&["out/a.txt"]).fate("out/b.txt", Fate::Left)),
            None
        );
        assert_eq!(refused(&[&sibling], &result), Some(rel("out")));
        assert_eq!(refused(&[&sibling], &Result::of(&["out/b.txt"])), None);
    }

    /// A result tells nothing about a file that its own configuration put
    /// into the tree in another state. A lookup refuses it there, as it does
    /// next to a sibling's file, and a restore of it removes nothing.
    #[test]
    fn a_lookup_refuses_a_result_that_tells_nothing_of_its_own_configurations_file() {
        let (_tmp, root) = workspace();
        let config = config(true, &[], &[]);
        write(&root, "gen/a.txt", "a", 50);
        write(&root, "gen/b.txt", "b", 50);
        // The configuration ran in two states. The first wrote `a.txt`, and
        // the second wrote both.
        let record = owned(&root, &["gen/a.txt", "gen/b.txt"]);
        let records = std::slice::from_ref(&record);
        let first = Result::of(&["gen/a.txt"]);
        assert_eq!(first.unsettled_folder(records, &config, &root), Some(rel("gen")));
        let restoring = first.begin(&record, &[], &config, &root);
        assert!(restoring.removed().is_empty());
        assert_eq!(names(&restoring.finish(&root)), ["gen/a.txt", "gen/b.txt"]);
        // The second state's result holds both files.
        let second = Result::of(&["gen/a.txt", "gen/b.txt"]);
        assert_eq!(second.unsettled_folder(records, &config, &root), None);
        // A result of the first state whose run removed `b.txt` by name.
        let naming = first.fate("gen/b.txt", Fate::Removed);
        assert_eq!(naming.unsettled_folder(records, &config, &root), None);
        let restoring = naming.begin(&record, &[], &config, &root);
        assert_eq!(restoring.removed(), [rel("gen/b.txt")]);
        assert_eq!(names(&restoring.finish(&root)), ["gen/a.txt"]);
    }

    /// A hit of a result that restores no file still removes the recorded
    /// files that the result's run removed. A lookup tells so without
    /// changing a file, and names a removal exactly where the restore
    /// plans one.
    #[test]
    fn a_lookup_tells_whether_a_hit_removes_a_file() {
        let (_tmp, root) = workspace();
        let config = config(true, &[], &["maps/keep.map"]);
        for path in ["maps/debug.map", "maps/keep.map", "maps/theirs.map"] {
            write(&root, path, "map", 50);
        }
        let record = owned(&root, &["maps/debug.map", "maps/keep.map"]);
        let sibling = owned(&root, &["maps/theirs.map"]);
        let records = [record.clone(), sibling.clone()];
        let removes = |result: &Result| result.removes_any(&records, &config, &root);
        let planned = |result: &Result| {
            let filter = OutputFilter::new(&config).unwrap();
            let is_input = result.is_input();
            let says = result.says(&is_input);
            let mut now = Now::new(&root);
            let restoring =
                record.plan_restore_at(&[&sibling], &filter, &result.archive_files, says, &mut now);
            restoring.removed().to_vec()
        };

        // The result's run removed the file by name, or emptied its folder,
        // which holds the sibling's file too.
        let named = Result::of(&[]).fate("maps/debug.map", Fate::Removed);
        assert!(removes(&named));
        assert_eq!(planned(&named), [rel("maps/debug.map")]);
        let emptied = Result::of(&[]).emptied("maps");
        assert!(removes(&emptied));
        assert_eq!(planned(&emptied), [rel("maps/debug.map"), rel("maps/theirs.map")]);
        let theirs = Result::of(&[]).fate("maps/theirs.map", Fate::Removed);
        assert!(removes(&theirs));
        // Neither the lookup nor the plan changed a file.
        assert_eq!(listed(&root, "maps").len(), 3);

        // Nothing to remove: the run met no recorded file, left the ones it
        // met, or removed one that the `output` config doesn't take.
        assert!(!removes(&Result::of(&[])));
        let left = Result::of(&[]).fate("maps/debug.map", Fate::Left);
        assert!(!removes(&left));
        let not_taken = Result::of(&[]).fate("maps/keep.map", Fate::Removed);
        assert!(!removes(&not_taken));
        assert!(planned(&not_taken).is_empty());
        // A result that is bound to its tree removes nothing.
        let bound = Result::of(&[]).fate("maps/debug.map", Fate::Removed).bound();
        assert!(!removes(&bound));
        assert!(planned(&bound).is_empty());
        // The hit overwrites a file that its archive holds.
        let archived = Result::of(&["maps/debug.map"]).fate("maps/debug.map", Fate::Removed);
        assert!(!removes(&archived));
        assert!(planned(&archived).is_empty());

        // A file that changed since its configuration left it is no longer
        // recorded, so no hit removes it.
        write(&root, "maps/debug.map", "by hand", 10);
        assert!(!removes(&named));
        assert!(planned(&named).is_empty());
    }

    /// A hit keeps the recorded files that the run of its result left, its
    /// own configuration's too. They stay in the record, each with the
    /// entry it had. A file that the run never met isn't among them.
    #[test]
    fn a_hit_keeps_the_files_that_its_run_left() {
        let (_tmp, root) = workspace();
        let config = config(true, &[], &[]);
        for path in ["gen/a.txt", "gen/b.txt", "gen/theirs.txt", "gen/failed.txt"] {
            write(&root, path, "task", 50);
        }
        let failed =
            tracked_run(&root, &OwnedOutputs::default(), &config, &["gen/failed.txt"], true);
        let record = tracked_run(&root, &failed, &config, &["gen/a.txt", "gen/b.txt"], false);
        let siblings = [owned(&root, &["gen/theirs.txt"])];
        let records = [record.clone(), siblings[0].clone()];

        // The run left `b.txt` and the sibling's file, and never met the
        // file that a failed run wrote since.
        let partly = Result::of(&["gen/a.txt"])
            .fate("gen/b.txt", Fate::Left)
            .fate("gen/theirs.txt", Fate::Left);
        assert_eq!(partly.unsettled_folder(&records, &config, &root), Some(rel("gen")));
        let leaving = partly.fate("gen/failed.txt", Fate::Left);
        assert_eq!(leaving.unsettled_folder(&records, &config, &root), None);
        let restoring = leaving.begin(&record, &siblings, &config, &root);
        assert!(restoring.removed().is_empty());
        assert_eq!(listed(&root, "gen").len(), 4);
        let next = restoring.finish(&root);
        assert_eq!(names(&next), ["gen/a.txt", "gen/b.txt", "gen/failed.txt"]);
        assert_eq!(next.files[&rel("gen/b.txt")], record.files[&rel("gen/b.txt")]);
        assert_eq!(marked(&next, Mark::Failed), ["gen/failed.txt"]);
        // A file that the result names as left keeps its entry the same
        // way, next to one it names as removed.
        let naming = Result::of(&["gen/a.txt"])
            .fate("gen/b.txt", Fate::Left)
            .fate("gen/failed.txt", Fate::Removed)
            .fate("gen/theirs.txt", Fate::Left);
        let restoring = naming.begin(&next, &siblings, &config, &root);
        assert_eq!(restoring.removed(), [rel("gen/failed.txt")]);
        assert_eq!(names(&restoring.finish(&root)), ["gen/a.txt", "gen/b.txt"]);
    }

    /// What a run told about the files of `recorded`, each as a scan before
    /// the run left it. `act` is what the run does to the tree, `listed` the
    /// folders it lists, and `reference` a time before it started.
    fn told_by(
        root: &AbsolutePath,
        recorded: &[&OwnedOutputs],
        listed: Option<&[&str]>,
        reference: Option<Reference>,
        act: impl FnOnce(),
    ) -> Told {
        let config = config(true, &[], &[]);
        let filter = OutputFilter::new(&config).unwrap();
        let listing = Listing::of(&mut Now::new(root), recorded.iter().copied());
        act();
        let listed = listed.map(set);
        let run = FinishedRun { listed: listed.as_ref(), reference, ..FinishedRun::default() };
        told(&mut Now::new(root), recorded.iter().copied(), &filter, &listing, &run)
    }

    fn emptied<const N: usize>(folders: [&str; N]) -> BTreeSet<RelativePathBuf> {
        folders.into_iter().map(rel).collect()
    }

    fn fates<const N: usize>(fates: [(&str, Fate); N]) -> BTreeMap<RelativePathBuf, Fate> {
        fates.into_iter().map(|(path, fate)| (rel(path), fate)).collect()
    }

    /// What a run did to the recorded files it found tells which folders
    /// it emptied, and file by file what it did in the others.
    #[test]
    fn a_run_tells_what_it_did_to_the_recorded_files_it_found() {
        let (_tmp, root) = workspace();
        let files = [
            "cleaned/a.txt",
            "cleaned/index.txt",
            "cleaned/deep/b.txt",
            "mixed/stale.txt",
            "mixed/kept.txt",
            "mixed/common.txt",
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
        // A run that touches nothing names every file it found as left.
        let nothing = told_by(&root, &[&intact], Some(&[]), None, || {});
        assert!(nothing.emptied.is_empty());
        assert_eq!(nothing.files.len(), files.len() - 1);
        assert!(nothing.files.values().all(|fate| *fate == Fate::Left));

        let told = told_by(&root, &[&intact], Some(&["cleaned"]), None, || {
            // The run lists `cleaned`, empties it, and writes
            // `cleaned/index.txt` again.
            fs::remove_dir_all(root.join("cleaned")).unwrap();
            write(&root, "cleaned/index.txt", "run", 10);
            // It removes one file of `mixed`, writes another again, and
            // leaves the third.
            fs::remove_file(root.join("mixed/stale.txt")).unwrap();
            write(&root, "mixed/common.txt", "run", 10);
            // It writes the one file of `rewritten` again, removes
            // `top.txt` and the changed file, and makes a folder where a
            // file was.
            write(&root, "rewritten/common.txt", "run", 10);
            fs::remove_file(root.join("top.txt")).unwrap();
            fs::remove_file(root.join("edited/d.txt")).unwrap();
            fs::remove_file(root.join("swapped/e")).unwrap();
            write(&root, "swapped/e/f.txt", "run", 10);
        });
        // `cleaned/deep` is gone. `rewritten` and `edited` tell nothing.
        assert_eq!(told.emptied, emptied(["cleaned", "cleaned/deep"]));
        let named = [
            ("mixed/kept.txt", Fate::Left),
            ("mixed/stale.txt", Fate::Removed),
            ("swapped/e", Fate::Removed),
            ("top.txt", Fate::Removed),
            ("untouched/c.txt", Fate::Left),
        ];
        assert_eq!(told.files, fates(named));

        // The files of every configuration count together: a second one's
        // file that the run left keeps the run from cleaning `cleaned`.
        write(&root, "cleaned/a.txt", "sibling", 50);
        write(&root, "cleaned/other.txt", "other sibling", 50);
        let first = owned(&root, &["cleaned/a.txt"]);
        let other = owned(&root, &["cleaned/other.txt"]);
        let told = told_by(&root, &[&first, &other], Some(&["cleaned"]), None, || {
            fs::remove_file(root.join("cleaned/a.txt")).unwrap();
        });
        assert!(told.emptied.is_empty());
        let named = [("cleaned/a.txt", Fate::Removed), ("cleaned/other.txt", Fate::Left)];
        assert_eq!(told.files, fates(named));
    }

    /// A tool that removes one stale file by name neither lists the folder
    /// nor makes it anew. Its run tells of that file alone, and a hit of its
    /// result removes no other file from the folder.
    #[test]
    fn a_run_that_removes_one_file_by_name_does_not_clean_the_folder() {
        let (_tmp, root) = workspace();
        let config = config(true, &[], &[]);
        write(&root, "site/index.txt", "app", 50);
        write(&root, "site/stats.txt", "server", 50);
        let record = owned(&root, &["site/index.txt", "site/stats.txt"]);
        let told = told_by(&root, &[&record], Some(&[]), None, || {
            fs::remove_file(root.join("site/stats.txt")).unwrap();
            write(&root, "site/index.txt", "app, again", 10);
        });
        assert!(told.emptied.is_empty());
        assert_eq!(told.files, fates([("site/stats.txt", Fate::Removed)]));

        // Another state of the task wrote `robots.txt` since. The result
        // tells nothing about it, so a lookup refuses the result, and a
        // restore of it leaves the file.
        write(&root, "site/robots.txt", "docs", 40);
        write(&root, "site/stats.txt", "docs", 40);
        let docs = owned(&root, &["site/robots.txt", "site/stats.txt"]);
        let result = Result { told, ..Result::of(&["site/index.txt"]) };
        let records = std::slice::from_ref(&docs);
        assert_eq!(result.unsettled_folder(records, &config, &root), Some(rel("site")));
        let restoring = result.begin(&OwnedOutputs::default(), records, &config, &root);
        assert_eq!(restoring.removed(), [rel("site/stats.txt")]);
        assert!(root.join("site/robots.txt").as_path().exists());
    }

    /// A tool that empties its output folder lists it. The run cleaned the
    /// folder when none of the files it held before is as it was, a file
    /// that no record names included.
    #[test]
    fn a_run_that_lists_and_empties_a_folder_cleans_it() {
        let (_tmp, root) = workspace();
        write(&root, "dist/a.js", "a", 50);
        write(&root, "dist/b.js", "b", 50);
        write(&root, "dist/hand.txt", "mine", 50);
        let record = owned(&root, &["dist/a.js", "dist/b.js"]);
        let empty = |keep: &'static [&'static str]| {
            let root = root.clone();
            move || {
                for name in ["a.js", "b.js", "hand.txt"] {
                    if !keep.contains(&name) {
                        fs::remove_file(root.join("dist").join(name)).unwrap();
                    }
                }
                write(&root, "dist/a.js", "a, again", 10);
            }
        };
        let restore = || {
            write(&root, "dist/a.js", "a", 50);
            write(&root, "dist/b.js", "b", 50);
            write(&root, "dist/hand.txt", "mine", 50);
            owned(&root, &["dist/a.js", "dist/b.js"])
        };

        // A run that removes the recorded files alone leaves the hand-made
        // one: it didn't empty the folder, though it listed it.
        let told = told_by(&root, &[&record], Some(&["dist"]), None, empty(&["hand.txt"]));
        assert!(told.emptied.is_empty());
        assert_eq!(told.files, fates([("dist/b.js", Fate::Removed)]));
        // A run that empties the folder without listing it, and that leaves
        // the folder where it was, gives nothing to go by either.
        let record = restore();
        let told = told_by(&root, &[&record], Some(&[]), None, empty(&[]));
        assert!(told.emptied.is_empty());
        assert_eq!(told.files, fates([("dist/b.js", Fate::Removed)]));
        // Neither does a run that tracking didn't record.
        let record = restore();
        let told = told_by(&root, &[&record], None, None, empty(&[]));
        assert!(told.emptied.is_empty());
        // A run that lists the folder and empties it cleaned it.
        let record = restore();
        let told = told_by(&root, &[&record], Some(&["dist"]), None, empty(&[]));
        assert_eq!(told.emptied, emptied(["dist"]));
        assert!(told.files.is_empty());
        // So did a run that removed the folder, listed or not.
        let record = restore();
        let told = told_by(&root, &[&record], None, None, || {
            fs::remove_dir_all(root.join("dist")).unwrap();
        });
        assert_eq!(told.emptied, emptied(["dist"]));
    }

    /// A tool that removes its output folder and makes it again leaves a
    /// folder that is newer than the start of the run: the run cleaned it,
    /// and the folders below it. A folder that was there before the run
    /// isn't new.
    #[tokio::test]
    async fn a_run_that_makes_a_folder_anew_cleans_it() {
        let (_tmp, root) = workspace();
        write(&root, "old/a.js", "a", 50);
        write(&root, "old/b.js", "b", 50);
        write(&root, "dist/a.js", "a", 50);
        write(&root, "dist/b.js", "b", 50);
        write(&root, "dist/assets/c.js", "c", 50);
        let files = ["old/a.js", "old/b.js", "dist/a.js", "dist/b.js", "dist/assets/c.js"];
        let record = owned(&root, &files);
        // Some Linux file systems keep no creation time.
        let Some(reference) = Reference::take(&root).await else { return };

        let told = told_by(&root, &[&record], None, Some(reference), || {
            // `old` keeps its folder, and loses `b.js` by name.
            fs::remove_file(root.join("old/b.js")).unwrap();
            write(&root, "old/a.js", "a, again", 10);
            // `dist` is removed and made again, with `assets` in it.
            fs::remove_dir_all(root.join("dist")).unwrap();
            write(&root, "dist/a.js", "a, again", 10);
            write(&root, "dist/assets/d.js", "d", 10);
        });
        assert_eq!(told.files.get(&rel("old/b.js")), Some(&Fate::Removed));
        assert!(!told.emptied.contains(&rel("old")));
        // Windows can give a folder that is made again under the name of a
        // removed one the creation time of the old folder. The run then
        // names the files it removed.
        let cleaned = emptied(["dist", "dist/assets"]);
        let named = [
            ("dist/assets/c.js", Fate::Removed),
            ("dist/b.js", Fate::Removed),
            ("old/b.js", Fate::Removed),
        ];
        if cfg!(windows) && told.emptied.is_empty() {
            assert_eq!(told.files, fates(named));
        } else {
            assert_eq!(told.emptied, cleaned);
            assert_eq!(told.files, fates([("old/b.js", Fate::Removed)]));
        }
    }

    /// The archive of a run that tracking recorded takes, of the owned
    /// files that the run didn't write, the ones the run read. It takes
    /// them all when the run carried state in, when its result is bound to
    /// its tree, and when nothing describes the run.
    #[test]
    fn an_archive_leaves_out_an_owned_file_that_its_run_neither_wrote_nor_read() {
        let (_tmp, root) = workspace();
        let config = config(true, &[], &[]);
        for path in ["server/index.js", "client/index.js", "client/compared.js"] {
            write(&root, path, "task", 50);
        }
        let written = ["server/index.js", "client/compared.js"];
        let previous = tracked_run(&root, &OwnedOutputs::default(), &config, &written, false);
        // The run writes `client/index.js`, compares `client/compared.js`
        // with what it would write, and never looks at `server`.
        write(&root, "client/index.js", "client", 10);
        let record = tracked_run(&root, &previous, &config, &["client/index.js"], false);
        let all = ["client/compared.js", "client/index.js", "server/index.js"];
        assert_eq!(names(&record), all);
        let read = |path: &RelativePathBuf| path.as_str() == "client/compared.js";
        let carried = |classified: Option<&Classified>| -> Vec<&str> {
            record.carried(classified, read).map(|path| path.as_str()).collect()
        };

        // The archive holds `client/index.js` as a file the run wrote.
        assert_eq!(carried(Some(&classified(&[], &[], true))), ["client/compared.js"]);
        assert_eq!(carried(Some(&classified(&[], &["tool.info"], true))), all);
        assert_eq!(carried(Some(&classified(&[], &[], false))), all);
        assert_eq!(carried(None), all);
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

        Result::of(&[]).emptied("dist").begin(&previous, &[], &config, &root);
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

        // The file ids, the state entries and whether the record is whole
        // come back too.
        let id = FileId::of(&root.join("dist/a.js"));
        let stamp = Stamp::of(&root.join("dist/a.js")).unwrap();
        let mut with_state = outputs;
        with_state.files.insert(rel("dist/a.js"), Owned { stamp, mark: Mark::Made, id });
        with_state.state.insert(rel("made.info"), StateEntry { stamp, id, carried: false });
        with_state.state.insert(rel("carried.info"), StateEntry { stamp, id: None, carried: true });
        with_state.whole = false;
        let decoded = OwnedOutputs::decode(&with_state.encode().unwrap()).unwrap();
        assert_eq!(decoded, with_state);
        assert!(!decoded.is_whole());
        assert_eq!(decoded.files[&rel("dist/a.js")].id, id);
        assert_eq!(
            decoded.carried_state().map(|path| path.as_str()).collect::<Vec<_>>(),
            ["carried.info"]
        );
        // A record with a state entry and no file isn't empty: the store
        // keeps it.
        let state_only = OwnedOutputs { state: decoded.state, ..OwnedOutputs::default() };
        assert!(!state_only.is_empty());
        assert!(state_only.owns_nothing());
    }

    /// A run of a task with inferred outputs that tracking recorded in full,
    /// which wrote `written` and also read `read` of them.
    fn recorded_run<'a>(
        written: &'a FxHashSet<RelativePathBuf>,
        read: &'a FxHashSet<RelativePathBuf>,
    ) -> FinishedRun<'a> {
        let tracked = Tracked {
            read_written: read,
            read_only: &|_| false,
            rename_targets: read,
            reference: None,
        };
        FinishedRun {
            tracked: Some((written, read)),
            accesses: Accesses::Recorded(tracked),
            ..FinishedRun::default()
        }
    }

    /// How the candidates of a run divide: `made` are the ones it made, and
    /// `state` the files that carried state into it. No owner vouches for
    /// a state file of a result that isn't whole.
    fn classified(made: &[&str], state: &[&str], whole: bool) -> Classified {
        let paths = |paths: &[&str]| paths.iter().copied().map(rel).collect();
        Classified {
            made: paths(made),
            state: paths(state),
            read_only: BTreeSet::new(),
            unvouched: if whole { BTreeSet::new() } else { paths(state) },
            whole,
        }
    }

    /// The state entries of `outputs`, each with whether its file carried
    /// something into the run.
    fn state_of(outputs: &OwnedOutputs) -> Vec<(&str, bool)> {
        outputs.state.iter().map(|(path, entry)| (path.as_str(), entry.carried)).collect()
    }

    /// A scan drops the owned files that are no longer as recorded, and a
    /// record that loses one is no longer whole. A state entry stays until
    /// its file is gone, changed or not.
    #[test]
    fn a_scan_drops_the_owned_files_that_changed_and_the_state_that_is_gone() {
        let (_tmp, root) = workspace();
        for path in ["dist/kept.js", "dist/changed.js", "dist/gone.js", "a.info", "b.info"] {
            write(&root, path, "task", 50);
        }
        write(&root, "c.info", "task", 50);
        let mut record = owned(&root, &["dist/kept.js", "dist/changed.js", "dist/gone.js"]);
        for path in ["a.info", "b.info", "c.info"] {
            let stamp = Stamp::of(&root.join(path)).unwrap();
            record.state.insert(rel(path), StateEntry { stamp, id: None, carried: true });
        }
        assert!(record.is_whole());
        // Nothing changed: the scan leaves the record as it is.
        assert_eq!(record.intact(&root), record);

        write(&root, "dist/changed.js", "by hand", 10);
        write(&root, "b.info", "by another tool", 10);
        fs::remove_file(root.join("dist/gone.js")).unwrap();
        fs::remove_file(root.join("c.info")).unwrap();
        let scanned = record.intact(&root);
        assert_eq!(names(&scanned), ["dist/kept.js"]);
        assert_eq!(state_of(&scanned), [("a.info", true), ("b.info", true)]);
        assert!(!scanned.is_whole());
        // The entry of the changed state file is the one the record had.
        assert_eq!(scanned.state[&rel("b.info")], record.state[&rel("b.info")]);

        // A record that loses a state entry alone stays whole, and one that
        // loses everything is empty.
        let state_gone = OwnedOutputs { files: scanned.files, ..record.clone() };
        assert!(state_gone.intact(&root).is_whole());
        fs::remove_file(root.join("dist/kept.js")).unwrap();
        fs::remove_file(root.join("a.info")).unwrap();
        fs::remove_file(root.join("b.info")).unwrap();
        assert!(record.intact(&root).is_empty());
    }

    /// The scan before a run notes what is at the path of every entry, for
    /// the rules that tell which files carried state into the run.
    #[test]
    fn the_scan_before_a_run_tells_how_each_entry_was() {
        let (_tmp, root) = workspace();
        for path in ["dist/same.js", "dist/changed.js", "dist/gone.js", "dist/folder.js"] {
            write(&root, path, "task", 50);
        }
        write(&root, "same.info", "task", 50);
        write(&root, "gone.info", "task", 50);
        let files = ["dist/same.js", "dist/changed.js", "dist/gone.js", "dist/folder.js"];
        let mut record = owned(&root, &files);
        for path in ["same.info", "gone.info"] {
            let stamp = Stamp::of(&root.join(path)).unwrap();
            let id = FileId::of(&root.join(path));
            record.state.insert(rel(path), StateEntry { stamp, id, carried: false });
        }
        record.whole = false;
        write(&root, "dist/changed.js", "by hand", 10);
        fs::remove_file(root.join("dist/gone.js")).unwrap();
        fs::remove_file(root.join("dist/folder.js")).unwrap();
        fs::create_dir(root.join("dist/folder.js")).unwrap();
        fs::remove_file(root.join("gone.info")).unwrap();

        let before = record.before(&mut Now::new(&root));
        assert!(!before.whole);
        let was = |held: &BTreeMap<RelativePathBuf, Held>| -> Vec<(Str, Was)> {
            held.iter().map(|(path, held)| (Str::from(path.as_str()), held.was)).collect()
        };
        assert_eq!(
            was(&before.files),
            [
                (Str::from("dist/changed.js"), Was::Changed),
                (Str::from("dist/folder.js"), Was::Changed),
                (Str::from("dist/gone.js"), Was::Gone),
                (Str::from("dist/same.js"), Was::AsRecorded),
            ]
        );
        assert_eq!(
            was(&before.state),
            [(Str::from("gone.info"), Was::Gone), (Str::from("same.info"), Was::AsRecorded),]
        );
        // The id is the one the record has.
        assert_eq!(before.state[&rel("same.info")].id, FileId::of(&root.join("same.info")));
        assert_eq!(before.files[&rel("dist/same.js")].id, None);
    }

    /// However many records name a path, one scan looks at it once.
    #[test]
    fn a_scan_looks_at_each_path_once() {
        let (_tmp, root) = workspace();
        write(&root, "dist/shared.js", "shared", 50);
        write(&root, "dist/a.js", "a", 50);
        write(&root, "dist/gone.js", "gone", 50);
        write(&root, "tool.info", "info", 50);
        let mut records = vec![
            owned(&root, &["dist/shared.js", "dist/a.js"]),
            owned(&root, &["dist/shared.js", "dist/gone.js"]),
            owned(&root, &["dist/shared.js"]),
        ];
        let stamp = Stamp::of(&root.join("tool.info")).unwrap();
        for record in &mut records {
            record.state.insert(rel("tool.info"), StateEntry { stamp, id: None, carried: true });
        }
        fs::remove_file(root.join("dist/gone.js")).unwrap();
        let looked = |path: &str| looks::at(&root.join(path));
        let paths = ["dist/shared.js", "dist/a.js", "dist/gone.js", "tool.info"];
        let before: Vec<usize> = paths.iter().map(|path| looked(path)).collect();

        let mut now = Now::new(&root);
        for record in &records {
            let _ = record.before(&mut now);
            let _ = record.scanned(&mut now);
            let _ = record.has_intact_file(&mut now);
        }
        let _ = Listing::of(&mut now, &records);
        for (path, before) in paths.iter().zip(before) {
            assert_eq!(looked(path) - before, 1, "{path}");
        }
    }

    /// The record of a run lists the files the run both read and wrote: the
    /// ones it made, and the ones that carried state into it. An entry of
    /// an earlier run that this run didn't touch lapses, and the record is
    /// whole when the run's result is.
    #[test]
    fn the_record_of_a_run_lists_the_state_of_that_run() {
        let (_tmp, root) = workspace();
        let config = config(true, &[], &[]);
        let filter = OutputFilter::new(&config).unwrap();
        for path in ["dist/a.js", "made.info", "carried.info", "old.info"] {
            write(&root, path, "task", 50);
        }
        let stamp = Stamp::of(&root.join("old.info")).unwrap();
        let mut previous = owned(&root, &["made.info"]);
        previous.state.insert(rel("old.info"), StateEntry { stamp, id: None, carried: true });
        let written = set(&["dist/a.js", "made.info", "carried.info", "gone.info"]);
        let read = set(&["made.info", "carried.info", "gone.info"]);
        let run = recorded_run(&written, &read);
        let classified = classified(&["made.info", "gone.info"], &["carried.info"], false);

        let next = previous.after_run_at(&filter, &run, Some(&classified), &mut Now::new(&root));
        // A file that the run read and wrote is owned if the configuration
        // owned it before, the run made it, or an owner vouches for it. No
        // owner vouches for `carried.info`, and `gone.info` isn't there.
        assert_eq!(names(&next), ["dist/a.js", "made.info"]);
        assert_eq!(state_of(&next), [("carried.info", true), ("made.info", false)]);
        assert!(!next.is_whole());
        let entry = next.state[&rel("carried.info")];
        assert_eq!(entry.stamp, Stamp::of(&root.join("carried.info")).unwrap());
        assert_eq!(entry.id, FileId::of(&root.join("carried.info")));
        assert_eq!(next.files[&rel("dist/a.js")].id, FileId::of(&root.join("dist/a.js")));

        // The record of a whole result is whole, and owns the state files
        // that the run wrote: an owner vouches for each.
        let whole = Classified { whole: true, unvouched: BTreeSet::new(), ..classified };
        let next = next.after_run_at(&filter, &run, Some(&whole), &mut Now::new(&root));
        assert!(next.is_whole());
        assert_eq!(names(&next), ["carried.info", "dist/a.js", "made.info"]);

        // A run that tracking didn't record in full tells nothing: the
        // record keeps the entries whose files are as recorded, and isn't
        // whole.
        write(&root, "made.info", "by hand", 10);
        let unrecorded = FinishedRun { accesses: Accesses::Unrecorded, ..FinishedRun::default() };
        let after = next.after_run_at(&filter, &unrecorded, None, &mut Now::new(&root));
        assert_eq!(state_of(&after), [("carried.info", true)]);
        assert!(!after.is_whole());

        // A task whose outputs aren't inferred records no state, and its
        // record is whole.
        let plain = after.after_run(&filter, &FinishedRun::default(), &root);
        assert!(plain.state.is_empty());
        assert!(plain.is_whole());
    }

    /// A hit keeps the state entries whose files its archive restored, with
    /// what they are now, and the ones whose files it left as they were. It
    /// adds the state files of its result that are there. The record is
    /// whole if it holds every file that the result's run left in place.
    #[test]
    fn a_hit_of_a_whole_result_carries_the_state_entries_over() {
        let (_tmp, root) = workspace();
        let config = config(true, &[], &[]);
        for path in ["dist/a.js", "restored.info", "kept.info", "changed.info", "result.info"] {
            write(&root, path, "task", 50);
        }
        let mut previous = owned(&root, &["dist/a.js"]);
        for (path, carried) in [
            ("restored.info", false),
            ("kept.info", true),
            ("changed.info", true),
            ("gone.info", true),
        ] {
            let stamp = Stamp::of(&root.join("kept.info")).unwrap();
            let stamp = Stamp::of(&root.join(path)).unwrap_or(stamp);
            previous.state.insert(rel(path), StateEntry { stamp, id: None, carried });
        }
        previous.whole = false;
        write(&root, "changed.info", "by another tool", 40);

        let result = Result::of(&["dist/a.js", "restored.info"])
            .with_state(&["result.info", "missing.info"]);
        let restoring = result.begin(&previous, &[], &config, &root);
        write(&root, "restored.info", "restored", 10);
        let next = restoring.finish(&root);
        assert_eq!(names(&next), ["dist/a.js", "restored.info"]);
        assert_eq!(
            state_of(&next),
            [("kept.info", true), ("restored.info", false), ("result.info", true),]
        );
        assert_eq!(
            next.state[&rel("restored.info")].stamp,
            Stamp::of(&root.join("restored.info")).unwrap()
        );
        assert!(next.is_whole());

        // A file that the result's run left in place, and that the record
        // doesn't hold, may be an output that the archive lacks.
        write(&root, "dist/left.js", "left", 50);
        let leaving = Result::of(&["dist/a.js"]).leaving(&["dist/left.js"]);
        assert!(!leaving.begin(&next, &[], &config, &root).finish(&root).is_whole());
        let holding = owned(&root, &["dist/a.js", "dist/left.js"]);
        assert!(leaving.begin(&holding, &[], &config, &root).finish(&root).is_whole());
    }

    /// The archive of a result that is bound to its tree may lack what its
    /// tool skipped. A hit of it removes nothing, keeps what the
    /// configuration owned, and leaves a record that isn't whole.
    #[test]
    fn a_hit_of_a_bound_result_removes_nothing() {
        let (_tmp, root) = workspace();
        let config = config(true, &[], &[]);
        for path in ["dist/a.js", "dist/b.js", "dist/changed.js", "dist/theirs.js"] {
            write(&root, path, "task", 50);
        }
        let previous = owned(&root, &["dist/a.js", "dist/b.js", "dist/changed.js"]);
        let siblings = [owned(&root, &["dist/theirs.js"])];
        write(&root, "dist/changed.js", "by hand", 40);
        write(&root, "tool.info", "info", 40);

        let result = Result::of(&["dist/b.js"]).emptied("dist").with_state(&["tool.info"]).bound();
        let restoring = result.begin(&previous, &siblings, &config, &root);
        assert!(restoring.removed().is_empty());
        let all = ["a.js", "b.js", "changed.js", "theirs.js"].map(Str::from);
        assert_eq!(listed(&root, "dist"), all.into());
        write(&root, "dist/b.js", "restored", 10);
        let next = restoring.finish(&root);
        assert_eq!(names(&next), ["dist/a.js", "dist/b.js"]);
        assert_eq!(next.files[&rel("dist/a.js")], previous.files[&rel("dist/a.js")]);
        assert_eq!(state_of(&next), [("tool.info", true)]);
        assert!(!next.is_whole());

        // The same result, were it whole, removes what its archive lacks.
        let whole = Result { bound: false, ..result };
        let restoring = whole.begin(&previous, &siblings, &config, &root);
        assert_eq!(restoring.removed(), [rel("dist/a.js"), rel("dist/theirs.js")]);
        assert_eq!(listed(&root, "dist"), ["b.js", "changed.js"].map(Str::from).into());
    }

    /// A file that a run of the configuration made, and that the run also
    /// read, is in the record as a state entry alone. It is still the
    /// cache's when a hit overwrites it, while it is as the run left it.
    #[test]
    fn a_file_that_a_run_made_is_the_caches_when_a_hit_overwrites_it() {
        let (_tmp, root) = workspace();
        let config = config(true, &[], &[]);
        for path in ["made.info", "edited.info", "carried.info"] {
            write(&root, path, "task", 50);
        }
        let mut previous = OwnedOutputs::default();
        for (path, carried) in
            [("made.info", false), ("edited.info", false), ("carried.info", true)]
        {
            let stamp = Stamp::of(&root.join(path)).unwrap();
            previous.state.insert(rel(path), StateEntry { stamp, id: None, carried });
        }
        write(&root, "edited.info", "by hand", 40);
        let (_cached, cached) = workspace();
        let files = ["made.info", "edited.info", "carried.info"];
        for path in files {
            write(&cached, path, "cached", 30);
        }

        let next = restore(&previous, &config, &cached, &files, &root);
        assert_eq!(marked(&next, Mark::Made), ["made.info"]);
        assert_eq!(marked(&next, Mark::Found), ["carried.info", "edited.info"]);
    }

    /// A sibling's record without the files that a hit removed is no longer
    /// whole.
    #[test]
    fn a_record_without_the_files_a_hit_removed_is_not_whole() {
        let (_tmp, root) = workspace();
        write(&root, "dist/a.js", "a", 50);
        write(&root, "dist/b.js", "b", 50);
        let record = owned(&root, &["dist/a.js", "dist/b.js"]);
        assert_eq!(record.clone().without(&[rel("dist/c.js")]), record);
        let left = record.without(&[rel("dist/a.js")]);
        assert_eq!(names(&left), ["dist/b.js"]);
        assert!(!left.is_whole());
    }
}
