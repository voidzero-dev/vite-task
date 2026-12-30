//! Tells which of a hit's outputs are still in place, so that they needn't be
//! restored.
//!
//! An output is in place if its content, permissions and modified time are what
//! a restore would give it. A hit finds that out by comparing the output with
//! the archive, and then records the output's version in a file next to the
//! archive. Once every output is recorded, and while each still has its
//! version, later hits needn't read the outputs or the archive.
//!
//! A record must never vouch for an output that changed since it was compared:
//!
//! - The version is looked up before the output is read, and only recorded if the
//!   output last changed before a time read from the clock of its file system.
//!   Otherwise a later change could fall into the same tick of the clock and
//!   leave the version as it is.
//! - An output that a program still has open for writing isn't recorded, nor is
//!   one on a file system where a change can go unnoticed (see
//!   [`FileVersion::can_be_kept`]).
//! - An output that was just restored isn't recorded, because another program may
//!   have written to it since.
//!
//! An output that isn't recorded is compared on every hit.

use std::{
    cell::OnceCell,
    ffi::OsStr,
    fs::{self, File, Metadata},
    io::{self, Read, Seek as _, Write as _},
    time::UNIX_EPOCH,
    vec,
};

use tar::EntryType;
use twox_hash::XxHash3_64;
use vt_path::{AbsolutePath, AbsolutePathBuf, RelativePath, RelativePathBuf};
use vt_str::Str;
use wincode::{SchemaRead, SchemaWrite};

use super::{deserialize_cache, serialize_cache};
use crate::session::execute::file_version::FileVersion;

/// What is at an output's path.
#[derive(Debug, PartialEq, Eq, SchemaWrite, SchemaRead)]
enum OutputVersion {
    /// Always a regular file.
    File(FileVersion),
    Link {
        target: Str,
    },
    /// Its entries don't matter: the outputs in it are recorded themselves, and
    /// a restore leaves the others alone.
    Folder {
        mode: u32,
    },
}

impl OutputVersion {
    fn of_path(path: &AbsolutePath) -> Option<Self> {
        let (metadata, file_version) = FileVersion::with_metadata(path).ok()?;
        if metadata.is_symlink() {
            Self::of_link(fs::read_link(path).ok()?.as_os_str())
        } else if metadata.is_dir() {
            Some(Self::of_folder(&metadata))
        } else {
            file_version.map(Self::File)
        }
    }

    fn of_link(target: &OsStr) -> Option<Self> {
        Some(Self::Link { target: target.to_str()?.into() })
    }

    fn of_folder(metadata: &Metadata) -> Self {
        Self::Folder { mode: mode(metadata) }
    }
}

/// The permissions that a restore gives an output. On Windows, that's only
/// whether it can be written to.
const MODE_MASK: u32 = if cfg!(windows) { 0o200 } else { 0o777 };

fn mode(metadata: &Metadata) -> u32 {
    let mut header = tar::Header::new_gnu();
    header.set_metadata(metadata);
    header.mode().unwrap_or(0) & MODE_MASK
}

/// The recorded outputs, in the order they have in the archive.
#[derive(Default, SchemaWrite, SchemaRead)]
struct Record {
    /// Whether every output in the archive is recorded.
    is_complete: bool,
    versions: Vec<(RelativePathBuf, OutputVersion)>,
}

impl Record {
    fn load(archive_path: &AbsolutePath) -> Option<Self> {
        let record = fs::read(record_path(archive_path)).ok()?;
        let (hash, content) = record.split_first_chunk()?;
        if XxHash3_64::oneshot(content).to_le_bytes() != *hash {
            return None;
        }
        deserialize_cache(content).ok()
    }

    /// A failure is fine: a file that is missing or cut off is ignored.
    fn save(&self, archive_path: &AbsolutePath) {
        if let Ok(content) = serialize_cache(self) {
            let hash = XxHash3_64::oneshot(&content).to_le_bytes();
            let _ = write_in_place(&record_path(archive_path), &[&hash, &content]);
        }
    }
}

/// The file next to the archive that holds the hash of the [`Record`], and then
/// the record. The hash guards against a file that was only partly written, by
/// a crash or by two runs at once.
fn record_path(archive_path: &AbsolutePath) -> AbsolutePathBuf {
    archive_path.with_extension("zst.versions")
}

/// Like `fs::write`, but without emptying the file first, which makes `ext4`
/// start writing it to the disk right away.
fn write_in_place(path: &AbsolutePath, parts: &[&[u8]]) -> io::Result<()> {
    let mut file = File::options().write(true).create(true).truncate(false).open(path)?;
    for part in parts {
        file.write_all(part)?;
    }
    let len = file.stream_position()?;
    file.set_len(len)
}

/// The current time of the file system that holds the archive, as the version of
/// a file written now. `None` if versions in it can't be recorded.
fn read_clock(archive_path: &AbsolutePath) -> Option<FileVersion> {
    if !FileVersion::can_be_kept(archive_path) {
        return None;
    }
    let path = record_path(archive_path);
    let mut now = None;
    // Linux may give the first write the time of the last tick, but once that
    // was looked up, a file system without ticks gives a later one.
    for _ in 0..2 {
        write_in_place(&path, &[&[0]]).ok()?;
        now = FileVersion::of_path(&path);
    }
    now
}

/// `version`, looked up before `file` was opened, if every later change to the
/// file will give it another one.
fn to_record(version: FileVersion, file: &File, now: &FileVersion) -> Option<OutputVersion> {
    (version.is_older_than(now) && !FileVersion::may_have_writer(file))
        .then_some(OutputVersion::File(version))
}

/// What [`OutputChecker::check`] found.
#[derive(Debug, PartialEq, Eq)]
pub enum Check {
    InPlace,
    /// It has to be unpacked, and the entry wasn't read.
    Changed,
    /// It has to be unpacked, but the entry was already read.
    ContentChanged,
}

/// Checks each output of an archive before it's restored, and records those that
/// are in place.
pub struct OutputChecker<'a> {
    workspace_root: &'a AbsolutePath,
    archive_path: &'a AbsolutePath,
    /// Read once it's needed, so that restoring outputs that are all missing
    /// doesn't take the time.
    now: OnceCell<Option<FileVersion>>,
    /// The outputs that were recorded before, from the current entry on.
    recorded: vec::IntoIter<(RelativePathBuf, OutputVersion)>,
    /// Whether these are all outputs.
    was_complete: bool,
    /// The folder that was missing when the last missing output was checked, so
    /// that the others in it needn't be looked up.
    missing_folder: Option<RelativePathBuf>,
    record: Record,
    /// Whether `record` has more than what was recorded before.
    is_new: bool,
    /// Where the content of an output and of its entry are read to, allocated
    /// once it's needed.
    buffers: [Vec<u8>; 2],
}

impl<'a> OutputChecker<'a> {
    pub fn new(workspace_root: &'a AbsolutePath, archive_path: &'a AbsolutePath) -> Self {
        let recorded = Record::load(archive_path).unwrap_or_default();
        Self {
            workspace_root,
            archive_path,
            now: OnceCell::new(),
            recorded: recorded.versions.into_iter(),
            was_complete: recorded.is_complete,
            missing_folder: None,
            record: Record { is_complete: true, versions: Vec::new() },
            is_new: false,
            buffers: Default::default(),
        }
    }

    /// Whether every output is recorded and still has its version, so that there
    /// is nothing to check or to restore.
    pub fn are_all_in_place(&self) -> bool {
        self.was_complete
            && self.recorded.as_slice().iter().all(|(path, version)| {
                OutputVersion::of_path(&self.workspace_root.join(path)).as_ref() == Some(version)
            })
    }

    /// Check the output of `entry`. Must be called for every entry, in order.
    ///
    /// # Errors
    ///
    /// Returns an error if the entry can't be read.
    pub fn check(&mut self, entry: &mut tar::Entry<'_, impl Read>) -> anyhow::Result<Check> {
        let is_recorded = self
            .recorded
            .as_slice()
            .first()
            .is_some_and(|(path, _)| *path.as_str().as_bytes() == *entry.path_bytes());
        let recorded = if is_recorded { self.recorded.next() } else { None };
        if let Some(folder) = &self.missing_folder
            && entry
                .path_bytes()
                .strip_prefix(folder.as_str().as_bytes())
                .is_some_and(|rest| rest.starts_with(b"/"))
        {
            return Ok(Check::Changed);
        }

        let rel_path = RelativePathBuf::new(entry.path()?)?;
        let path = self.workspace_root.join(&rel_path);
        let recorded = recorded.map(|(_, version)| version);
        let (check, version) = self.compare(&path, entry, recorded.as_ref())?;
        if let Some(version) = version {
            self.is_new |= recorded.as_ref() != Some(&version);
            self.record.versions.push((rel_path, version));
        } else {
            self.record.is_complete = false;
            if check == Check::Changed {
                self.missing_folder = topmost_missing_folder(self.workspace_root, &rel_path);
            }
        }
        Ok(check)
    }

    /// Compare the output at `path` with `entry`. Returns its version too if
    /// it's in place and can be recorded.
    fn compare(
        &mut self,
        path: &AbsolutePath,
        entry: &mut tar::Entry<'_, impl Read>,
        recorded: Option<&OutputVersion>,
    ) -> io::Result<(Check, Option<OutputVersion>)> {
        const CHANGED: (Check, Option<OutputVersion>) = (Check::Changed, None);
        let Ok((metadata, version)) = FileVersion::with_metadata(path) else {
            return Ok(CHANGED);
        };
        let version = version.map(OutputVersion::File);
        if version.is_some() && version.as_ref() == recorded {
            return Ok((Check::InPlace, version));
        }

        match entry.header().entry_type() {
            EntryType::Directory if metadata.is_dir() && has_mode(&metadata, entry)? => {
                Ok((Check::InPlace, Some(OutputVersion::of_folder(&metadata))))
            }
            // Windows has links to files and links to folders, and a restore
            // picks the one that fits the target.
            EntryType::Symlink if metadata.is_symlink() && cfg!(unix) => {
                Ok(match (entry.link_name()?, fs::read_link(path)) {
                    (Some(archived), Ok(target)) if archived.as_os_str() == target.as_os_str() => {
                        (Check::InPlace, OutputVersion::of_link(target.as_os_str()))
                    }
                    _ => CHANGED,
                })
            }
            EntryType::Regular if is_file_like(&metadata, entry)? => {
                // The version must be from after the clock was read, and of the
                // file that is compared.
                let now = self.now();
                let Ok((metadata, version)) = FileVersion::with_metadata(path) else {
                    return Ok(CHANGED);
                };
                if !is_file_like(&metadata, entry)? {
                    return Ok(CHANGED);
                }
                let Ok(mut file) = File::open(path) else { return Ok(CHANGED) };
                let version = now.zip(version).and_then(|(now, v)| to_record(v, &file, &now));
                Ok(if self.has_content(&mut file, entry)? {
                    (Check::InPlace, version)
                } else {
                    (Check::ContentChanged, None)
                })
            }
            _ => Ok(CHANGED),
        }
    }

    fn now(&self) -> Option<FileVersion> {
        *self.now.get_or_init(|| read_clock(self.archive_path))
    }

    /// Whether `file` has the content of `entry`.
    fn has_content(&mut self, file: &mut File, entry: &mut impl Read) -> io::Result<bool> {
        let [archived, actual] = &mut self.buffers;
        for buffer in [&mut *archived, &mut *actual] {
            buffer.resize(64 * 1024, 0);
        }
        loop {
            let len = entry.read(archived)?;
            if len == 0 {
                // The file may have grown since its size was looked up.
                return Ok(file.read(actual).is_ok_and(|len| len == 0));
            }
            if file.read_exact(&mut actual[..len]).is_err() || actual[..len] != archived[..len] {
                return Ok(false);
            }
        }
    }

    /// Save the record, once every entry was checked. Those that had to be
    /// unpacked aren't recorded: the next hit compares them.
    pub fn save(self) {
        // Reading the clock overwrites the record.
        if (self.is_new || self.now.get().is_some()) && self.now().is_some() {
            self.record.save(self.archive_path);
        }
    }
}

/// The topmost folder above `path` that is missing.
fn topmost_missing_folder(
    workspace_root: &AbsolutePath,
    path: &RelativePathBuf,
) -> Option<RelativePathBuf> {
    let mut missing = None;
    let mut folder = path.parent();
    while let Some(parent) = folder
        && !parent.as_str().is_empty()
        && fs::symlink_metadata(workspace_root.join(parent))
            .is_err_and(|err| err.kind() == io::ErrorKind::NotFound)
    {
        missing = Some(parent);
        folder = parent.parent();
    }
    missing.map(RelativePath::to_relative_path_buf)
}

fn has_mode(metadata: &Metadata, entry: &tar::Entry<'_, impl Read>) -> io::Result<bool> {
    Ok(entry.header().mode()? & MODE_MASK == mode(metadata))
}

/// Whether this is a file with everything that a restore gives it, except
/// perhaps the content.
fn is_file_like(metadata: &Metadata, entry: &tar::Entry<'_, impl Read>) -> io::Result<bool> {
    // Unpacking sets the modified time in whole seconds.
    let modified = metadata.modified()?.duration_since(UNIX_EPOCH).map(|time| time.as_secs());
    Ok(metadata.is_file()
        && has_mode(metadata, entry)?
        && metadata.len() == entry.size()
        && modified.ok() == Some(entry.header().mtime()?))
}

/// Remove the archive at `archive_path` and its record. Best-effort: either may
/// already be missing, for example after a crash.
pub fn remove_archive(archive_path: &AbsolutePath) {
    let _ = fs::remove_file(archive_path);
    let _ = fs::remove_file(record_path(archive_path));
}

#[cfg(test)]
mod tests {
    use std::fs::FileTimes;

    use tempfile::TempDir;

    use super::{super::archive, *};

    const FILE: &str = "dist/a.js";
    const FOLDER: &str = "dist/empty";

    /// A workspace with a file and an empty folder as outputs, and their
    /// archive.
    struct Workspace {
        _temp: TempDir,
        root: AbsolutePathBuf,
        archive: AbsolutePathBuf,
    }

    impl Workspace {
        fn new() -> Self {
            let temp = TempDir::new().unwrap();
            let base = AbsolutePathBuf::new(temp.path().to_path_buf()).unwrap();
            let workspace = Self {
                _temp: temp,
                root: base.join("workspace"),
                archive: base.join("cache/entry.tar.zst"),
            };
            fs::create_dir(base.join("cache")).unwrap();
            fs::create_dir_all(workspace.root.join(FOLDER)).unwrap();
            fs::write(workspace.root.join(FILE), "built").unwrap();
            workspace.archive(&workspace.archive, &[FILE]);
            workspace
        }

        fn file(&self) -> AbsolutePathBuf {
            self.root.join(FILE)
        }

        fn archive(&self, archive: &AbsolutePath, files: &[&str]) {
            let files: Vec<_> =
                files.iter().map(|path| RelativePathBuf::new(path).unwrap()).collect();
            let folders = [RelativePathBuf::new(FOLDER).unwrap()];
            archive::create_output_archive(&self.root, &files, &folders, archive).unwrap();
        }

        /// What a hit does.
        fn restore(&self) {
            archive::extract_output_archive(&self.root, &self.archive).unwrap();
        }

        fn is_recorded(&self) -> bool {
            OutputChecker::new(&self.root, &self.archive).are_all_in_place()
        }

        /// Hits record the outputs once their clock has moved on, except where
        /// that can't be relied on.
        fn restore_until_recorded(&self) {
            self.restore();
            while !self.is_recorded() && FileVersion::can_be_kept(&self.archive) {
                self.restore();
            }
        }

        /// The version of the file, which changes if it's rewritten.
        fn version(&self) -> FileVersion {
            FileVersion::of_path(&self.file()).unwrap()
        }

        #[track_caller]
        fn assert_restored(&self) {
            assert_eq!(fs::read_to_string(self.file()).unwrap(), "built");
            assert!(!fs::symlink_metadata(self.file()).unwrap().is_symlink());
            assert!(self.root.join(FOLDER).as_path().is_dir());
        }
    }

    /// Write `content` in place and set the modified time back.
    fn rewrite(path: &AbsolutePath, content: &str) {
        let modified = fs::metadata(path).unwrap().modified().unwrap();
        fs::write(path, content).unwrap();
        let file = File::options().write(true).open(path).unwrap();
        file.set_times(FileTimes::new().set_modified(modified)).unwrap();
    }

    #[test]
    fn outputs_in_place_are_left_alone() {
        let workspace = Workspace::new();
        let version = workspace.version();
        workspace.restore_until_recorded();
        assert_eq!(workspace.version(), version);

        fs::remove_dir_all(workspace.root.join("dist")).unwrap();
        assert!(!workspace.is_recorded());
        workspace.restore();
        workspace.assert_restored();
        // What was just restored isn't recorded, but the next hit compares it.
        assert!(!workspace.is_recorded());
        let version = workspace.version();
        workspace.restore_until_recorded();
        assert_eq!(workspace.version(), version);

        // Other files don't matter: a restore leaves them alone.
        fs::write(workspace.root.join("dist/other.js"), "other").unwrap();
        fs::write(workspace.root.join("dist/empty/other.js"), "other").unwrap();
        workspace.restore();
        assert_eq!(workspace.version(), version);
        assert_eq!(workspace.is_recorded(), FileVersion::can_be_kept(&workspace.archive));
    }

    #[test]
    fn only_changed_outputs_are_restored() {
        let workspace = Workspace::new();
        let other = workspace.root.join("dist/b.js");
        fs::write(&other, "other").unwrap();
        workspace.archive(&workspace.archive, &[FILE, "dist/b.js"]);
        let version = workspace.version();
        fs::write(&other, "edited").unwrap();
        workspace.restore();
        assert_eq!(fs::read_to_string(&other).unwrap(), "other");
        assert_eq!(workspace.version(), version);
        workspace.restore_until_recorded();
        assert_eq!(workspace.version(), version);
    }

    /// Neither the size nor the modified time shows the change, and it comes as
    /// soon after the output was archived, compared or restored as it can.
    #[test]
    fn file_rewritten_right_after_a_hit_is_restored() {
        let workspace = Workspace::new();
        for round in 0..300 {
            workspace.archive(&workspace.archive, &[FILE]);
            for _ in 0..round % 3 {
                workspace.restore();
            }
            rewrite(&workspace.file(), "BUILT");
            assert!(!workspace.is_recorded());
            workspace.restore();
            workspace.assert_restored();
        }
    }

    #[test]
    fn replaced_or_changed_outputs_are_restored() {
        type Change = fn(&AbsolutePath, &AbsolutePath);
        let changes: [(&str, Change); 8] = [
            ("file removed", |file, _| fs::remove_file(file).unwrap()),
            ("file replaced", |file, _| {
                let other = file.with_extension("other");
                fs::copy(file, &other).unwrap();
                rewrite(&other, "BUILT");
                fs::rename(&other, file).unwrap();
            }),
            ("file emptied", |file, _| fs::write(file, "").unwrap()),
            ("file appended to", |file, _| {
                File::options().append(true).open(file).unwrap().write_all(b"!").unwrap();
            }),
            ("file replaced by a link to it", |file, _| {
                let moved = file.with_extension("moved");
                fs::rename(file, &moved).unwrap();
                #[cfg(unix)]
                std::os::unix::fs::symlink(&moved, file).unwrap();
                #[cfg(windows)]
                std::os::windows::fs::symlink_file(&moved, file).unwrap();
            }),
            ("file edited through a hard link", |file, _| {
                let link = file.with_extension("link");
                fs::hard_link(file, &link).unwrap();
                rewrite(&link, "BUILT");
            }),
            ("folder removed", |_, folder| fs::remove_dir(folder).unwrap()),
            ("both", |file, folder| {
                fs::remove_dir(folder).unwrap();
                rewrite(file, "BUILT");
            }),
        ];
        for (name, change) in changes {
            for is_recorded in [false, true] {
                let workspace = Workspace::new();
                if is_recorded {
                    workspace.restore_until_recorded();
                }
                change(&workspace.file(), &workspace.root.join(FOLDER));
                assert!(!workspace.is_recorded(), "{name}");
                workspace.restore();
                workspace.assert_restored();
            }
        }
    }

    /// As it always did, a hit gives outputs the permissions and the modified
    /// time from the archive.
    #[test]
    fn permissions_and_modified_time_are_restored() {
        let workspace = Workspace::new();
        let file = workspace.file();
        let modified = || {
            let modified = fs::metadata(&file).unwrap().modified().unwrap();
            modified.duration_since(UNIX_EPOCH).unwrap().as_secs()
        };
        let archived = modified();
        File::options()
            .write(true)
            .open(&file)
            .unwrap()
            .set_times(FileTimes::new().set_modified(UNIX_EPOCH))
            .unwrap();
        workspace.restore();
        assert_eq!(modified(), archived);

        #[cfg(unix)]
        for path in [file, workspace.root.join(FOLDER)] {
            use std::os::unix::fs::PermissionsExt as _;
            let mode = || fs::metadata(&path).unwrap().permissions().mode() & 0o777;
            let archived = mode();
            workspace.restore_until_recorded();
            fs::set_permissions(&path, fs::Permissions::from_mode(0o500)).unwrap();
            workspace.restore();
            assert_eq!(mode(), archived);
        }
    }

    // Unix only: a hit always restores links on Windows.
    #[cfg(unix)]
    #[test]
    fn link_is_left_alone_until_its_target_changes() {
        let workspace = Workspace::new();
        let link = workspace.root.join("dist/link");
        std::os::unix::fs::symlink("a.js", &link).unwrap();
        workspace.archive(&workspace.archive, &[FILE, "dist/link"]);
        let inode = || std::os::unix::fs::MetadataExt::ino(&fs::symlink_metadata(&link).unwrap());
        let first = inode();
        workspace.restore_until_recorded();
        assert_eq!(inode(), first);

        fs::remove_file(&link).unwrap();
        std::os::unix::fs::symlink("b.js", &link).unwrap();
        workspace.restore();
        assert_eq!(fs::read_link(&link).unwrap().to_str(), Some("a.js"));
    }

    #[test]
    fn record_belongs_to_the_files_not_the_path() {
        let mut workspace = Workspace::new();
        workspace.restore_until_recorded();
        let recorded = workspace.is_recorded();
        let moved = workspace.root.with_extension("moved");
        fs::rename(&workspace.root, &moved).unwrap();
        assert!(!workspace.is_recorded());
        workspace.root = moved;
        assert_eq!(workspace.is_recorded(), recorded);

        let copy = workspace.root.with_extension("copy");
        fs::create_dir_all(copy.join(FOLDER)).unwrap();
        fs::copy(workspace.root.join(FILE), copy.join(FILE)).unwrap();
        workspace.root = copy;
        assert!(!workspace.is_recorded());
    }

    #[test]
    fn entries_with_the_same_output_do_not_vouch_for_each_other() {
        let workspace = Workspace::new();
        workspace.restore_until_recorded();
        rewrite(&workspace.file(), "BUILT");
        let other_archive = workspace.archive.parent().unwrap().join("other.tar.zst");
        workspace.archive(&other_archive, &[FILE]);
        workspace.restore_until_recorded();
        workspace.assert_restored();
        assert!(!OutputChecker::new(&workspace.root, &other_archive).are_all_in_place());
        archive::extract_output_archive(&workspace.root, &other_archive).unwrap();
        assert_eq!(fs::read_to_string(workspace.file()).unwrap(), "BUILT");
        assert!(!workspace.is_recorded());
    }

    /// The program writes to memory that is already marked as changed, which
    /// doesn't update the times.
    #[cfg(unix)]
    #[test]
    fn file_changed_through_an_open_memory_map_is_restored() {
        use std::{os::fd::AsRawFd as _, ptr};

        use nix::libc::{MAP_FAILED, MAP_SHARED, PROT_READ, PROT_WRITE, mmap, munmap};

        let workspace = Workspace::new();
        let map = {
            let file = File::options().read(true).write(true).open(workspace.file()).unwrap();
            // SAFETY: maps the open file at an address the system picks.
            unsafe {
                mmap(ptr::null_mut(), 5, PROT_READ | PROT_WRITE, MAP_SHARED, file.as_raw_fd(), 0)
            }
        };
        assert_ne!(map, MAP_FAILED);
        // SAFETY: the map is writable and nothing else in this process uses it.
        let write = |byte| unsafe { map.cast::<u8>().write_volatile(byte) };
        write(b'b');
        workspace.archive(&workspace.archive, &[FILE]);
        workspace.restore();
        write(b'B');
        assert_eq!(fs::read_to_string(workspace.file()).unwrap(), "Built");
        workspace.restore();
        workspace.assert_restored();
        // SAFETY: this is the map from above, which isn't used after this.
        assert_eq!(unsafe { munmap(map, 5) }, 0);
    }

    #[test]
    fn file_is_only_recorded_once_the_clock_moved_past_it() {
        let workspace = Workspace::new();
        let file = File::open(workspace.file()).unwrap();
        let version = workspace.version();
        // Another change could have the same time.
        assert!(to_record(version, &file, &version).is_none());
        if FileVersion::can_be_kept(&workspace.archive) {
            while to_record(version, &file, &read_clock(&workspace.archive).unwrap()).is_none() {}
        }
    }

    #[test]
    fn broken_record_is_ignored() {
        let workspace = Workspace::new();
        workspace.restore_until_recorded();
        let path = record_path(&workspace.archive);
        let Ok(record) = fs::read(&path) else {
            assert!(!FileVersion::can_be_kept(&workspace.archive));
            return;
        };
        let mut flipped = record.clone();
        *flipped.last_mut().unwrap() ^= 1;
        let zeros = vec![0; record.len()];
        for broken in [&[][..], &[0], &record[..8], &record[..record.len() - 1], &flipped, &zeros] {
            fs::write(&path, broken).unwrap();
            assert!(!workspace.is_recorded());
            workspace.restore_until_recorded();
            workspace.assert_restored();
        }

        // A missing archive is reported by the restore.
        fs::remove_file(&workspace.archive).unwrap();
        assert!(archive::extract_output_archive(&workspace.root, &workspace.archive).is_err());
    }

    #[test]
    fn removing_an_archive_removes_its_record() {
        let workspace = Workspace::new();
        remove_archive(&workspace.archive);
        assert_eq!(fs::read_dir(workspace.archive.parent().unwrap()).unwrap().count(), 0);
        remove_archive(&workspace.archive);
    }
}
