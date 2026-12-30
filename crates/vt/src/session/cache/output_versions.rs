//! Tells whether a hit's outputs are still in place, without reading them.
//!
//! When outputs are archived or restored, the version of each one is recorded
//! in a file next to the archive. While every output still has its version, the
//! outputs are what a restore would write, so the restore can be skipped. With
//! no record, or one that doesn't match, every output is restored: a record is
//! never needed, only trusted.
//!
//! A version only helps if every later change gives the file another one. A
//! change can go unnoticed if it falls into the same tick of the file system's
//! clock as the one before. So the clock is read first, by writing a file next
//! to the archive, and an output is only recorded if it last changed before
//! that. Outputs in another file system than the archive aren't recorded, since
//! its clock may differ.
//!
//! See [`FileVersion`] for the changes that can go unnoticed even so.

use std::{
    ffi::OsStr,
    fs,
    io::{self, Write as _},
    thread,
    time::{Duration, Instant, UNIX_EPOCH},
};

use twox_hash::XxHash3_64;
use vt_path::{AbsolutePath, AbsolutePathBuf, RelativePathBuf};
use vt_str::Str;
use wincode::{SchemaRead, SchemaWrite};

use super::{deserialize_cache, serialize_cache};
use crate::session::execute::file_version::FileVersion;

/// What is at an output's path.
#[derive(Debug, PartialEq, Eq, SchemaWrite, SchemaRead)]
pub enum OutputVersion {
    File(FileVersion),
    /// The mode tells a link to a folder from one to a file on Windows.
    Link {
        target: Str,
        mode: u32,
    },
    /// Its entries don't matter: the outputs in it are recorded themselves, and
    /// a restore leaves the others alone.
    Folder {
        mode: u32,
    },
}

impl OutputVersion {
    /// The version of what is at `path`, or `None` if nothing is there or
    /// there's no telling whether it changed.
    pub fn of_path(path: &AbsolutePath) -> Option<Self> {
        Self::with_metadata(path).map(|(_, version)| version)
    }

    fn with_metadata(path: &AbsolutePath) -> Option<(fs::Metadata, Self)> {
        let (metadata, file_version) = FileVersion::with_metadata(path)?;
        let version = if metadata.is_dir() {
            Self::Folder { mode: mode(&metadata) }
        } else if metadata.is_symlink() {
            let target = fs::read_link(path).ok()?;
            Self::Link { target: target.to_str()?.into(), mode: mode(&metadata) }
        } else {
            Self::File(file_version?)
        };
        Some((metadata, version))
    }

    /// The version of what was just unpacked from `entry` to `path`, or `None`
    /// if something else is there by now, such as what a concurrent run
    /// restored.
    pub fn of_unpacked(path: &AbsolutePath, entry: &tar::Entry<'_, impl io::Read>) -> Option<Self> {
        let (metadata, version) = Self::with_metadata(path)?;
        let kind = entry.header().entry_type();
        let is_unpacked = match &version {
            // Unpacking sets the modified time from the archive, in whole
            // seconds, and any later write sets it to the current time.
            Self::File(_) => {
                let modified = UNIX_EPOCH + Duration::from_secs(entry.header().mtime().ok()?);
                kind.is_file() && metadata.modified().ok()? == modified
            }
            Self::Link { target, .. } => {
                kind.is_symlink() && *entry.link_name().ok()?? == *OsStr::new(target)
            }
            Self::Folder { .. } => kind.is_dir(),
        };
        is_unpacked.then_some(version)
    }

    /// Whether every change after `now` gives the output another version.
    pub fn is_settled(&self, now: &FileVersion) -> bool {
        match self {
            Self::File(version) => version.is_older_than(now),
            Self::Link { .. } | Self::Folder { .. } => true,
        }
    }
}

/// The permissions, and on Unix the type.
#[cfg(unix)]
fn mode(metadata: &fs::Metadata) -> u32 {
    std::os::unix::fs::MetadataExt::mode(metadata)
}

/// The attributes, such as read-only, and whether it's a folder or, for a link,
/// one to a folder.
#[cfg(windows)]
fn mode(metadata: &fs::Metadata) -> u32 {
    std::os::windows::fs::MetadataExt::file_attributes(metadata)
}

/// The record of the outputs of one archive, while it's created or restored.
pub struct Recording {
    path: AbsolutePathBuf,
    /// `None` once there is an output that can't be recorded.
    versions: Option<Vec<(RelativePathBuf, OutputVersion)>>,
}

impl Recording {
    pub fn new(archive_path: &AbsolutePath) -> Self {
        Self { path: record_path(archive_path), versions: Some(Vec::new()) }
    }

    /// The current time of the file system that holds the archive, as the
    /// version of a file written now. `None` if versions of files in it can't
    /// be recorded.
    pub fn read_clock(&self) -> Option<FileVersion> {
        let mut now = None;
        // Linux may give the first write the time of the last tick, but once
        // that was looked up, a file system without ticks gives a later one.
        for _ in 0..2 {
            write_in_place(&self.path, &[0]).ok()?;
            now = FileVersion::of_path(&self.path);
        }
        now.filter(|_| FileVersion::can_be_kept(&self.path))
    }

    /// Add the output at `path`. If either is missing, there will be no record.
    pub fn push(&mut self, path: Option<RelativePathBuf>, version: Option<OutputVersion>) {
        match (&mut self.versions, path, version) {
            (Some(versions), Some(path), Some(version)) => versions.push((path, version)),
            _ => self.versions = None,
        }
    }

    /// Save the record of outputs that were just restored to `workspace_root`,
    /// if they're all still as added. Waits up to `max_wait` for the clock to
    /// move past them, which takes milliseconds where it has ticks.
    pub fn save_restored(mut self, workspace_root: &AbsolutePath, max_wait: Duration) {
        const PAUSE: Duration = Duration::from_millis(1);
        let start = Instant::now();
        while let Some(versions) = &self.versions {
            let now = self.read_clock();
            if now.is_some_and(|now| versions.iter().all(|(_, version)| version.is_settled(&now))) {
                break;
            }
            if now.is_none() || start.elapsed() + PAUSE > max_wait {
                self.versions = None;
                break;
            }
            #[expect(clippy::disallowed_methods, reason = "nothing tells when a clock ticks")]
            thread::sleep(PAUSE);
        }
        // Another program may have changed an output since it was restored.
        self.versions = self.versions.filter(|versions| are_current(versions, workspace_root));
        self.save();
    }

    /// Save the record, or remove it if an output can't be recorded. A failure
    /// is fine: a record that is missing or cut off is ignored.
    pub fn save(self) {
        let saved = self.versions.and_then(|versions| serialize_cache(&versions).ok()).is_some_and(
            |content| {
                let hash = XxHash3_64::oneshot(&content).to_le_bytes();
                write_in_place(&self.path, &[&hash, &*content].concat()).is_ok()
            },
        );
        if !saved {
            let _ = fs::remove_file(&self.path);
        }
    }
}

/// Like `fs::write`, but without emptying the file first, which makes `ext4`
/// start writing it to the disk right away.
fn write_in_place(path: &AbsolutePath, content: &[u8]) -> io::Result<()> {
    let mut file = fs::File::options().write(true).create(true).truncate(false).open(path)?;
    file.write_all(content)?;
    file.set_len(content.len() as u64)
}

/// The file next to the archive that holds the hash of the versions, and then
/// the versions. The hash guards against a file that was only partly written,
/// by a crash or by two runs at once.
fn record_path(archive_path: &AbsolutePath) -> AbsolutePathBuf {
    archive_path.with_extension("zst.versions")
}

fn are_current(
    versions: &[(RelativePathBuf, OutputVersion)],
    workspace_root: &AbsolutePath,
) -> bool {
    versions.iter().all(|(path, version)| {
        OutputVersion::of_path(&workspace_root.join(path)).as_ref() == Some(version)
    })
}

/// Whether every output of the archive at `archive_path` is in place under
/// `workspace_root`, as it was last archived or restored.
pub fn are_untouched(workspace_root: &AbsolutePath, archive_path: &AbsolutePath) -> bool {
    let read = || {
        let record = fs::read(record_path(archive_path)).ok()?;
        let (hash, content) = record.split_first_chunk()?;
        (XxHash3_64::oneshot(content).to_le_bytes() == *hash)
            .then(|| deserialize_cache::<Vec<_>>(content).ok())?
    };
    // Without its archive, the entry is broken, and a restore says so.
    archive_path.as_path().exists()
        && read().is_some_and(|versions| are_current(&versions, workspace_root))
}

/// Remove the archive at `archive_path` and its record. Best-effort: either may
/// already be missing, for example after a crash.
pub fn remove_archive(archive_path: &AbsolutePath) {
    let _ = fs::remove_file(archive_path);
    let _ = fs::remove_file(record_path(archive_path));
}

#[cfg(test)]
mod tests {
    use std::fs::{File, FileTimes};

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

        /// Archive `files` and the folder until the outputs are recorded, which
        /// takes more than one try if they were written in this clock tick.
        fn archive(&self, archive: &AbsolutePath, files: &[&str]) {
            let files: Vec<_> = files.iter().map(|path| rel(path)).collect();
            retry_until_recorded(archive, || {
                archive::create_output_archive(&self.root, &files, &[rel(FOLDER)], archive)
                    .unwrap();
            });
        }

        fn restore(&self) {
            retry_until_recorded(&self.archive, || {
                archive::extract_output_archive(&self.root, &self.archive).unwrap();
            });
        }

        fn is_untouched(&self) -> bool {
            are_untouched(&self.root, &self.archive)
        }
    }

    fn retry_until_recorded(archive: &AbsolutePath, run: impl Fn()) {
        let start = Instant::now();
        loop {
            run();
            if record_path(archive).as_path().exists() {
                break;
            }
            assert!(start.elapsed() < Duration::from_secs(60), "the outputs are never recorded");
            #[expect(clippy::disallowed_methods, reason = "nothing tells when a clock ticks")]
            thread::sleep(Duration::from_millis(1));
        }
    }

    fn rel(path: &str) -> RelativePathBuf {
        RelativePathBuf::new(path).unwrap()
    }

    /// Write `content` in place and set the modified time back.
    fn rewrite(path: &AbsolutePath, content: &str) {
        let modified = fs::metadata(path).unwrap().modified().unwrap();
        fs::write(path, content).unwrap();
        let file = File::options().write(true).open(path).unwrap();
        file.set_times(FileTimes::new().set_modified(modified)).unwrap();
    }

    #[test]
    fn outputs_are_untouched_after_archiving_and_restoring() {
        let workspace = Workspace::new();
        assert!(workspace.is_untouched());

        fs::remove_dir_all(workspace.root.join("dist")).unwrap();
        assert!(!workspace.is_untouched());
        workspace.restore();
        assert!(workspace.is_untouched());

        // Other files don't matter: a restore leaves them alone.
        fs::write(workspace.root.join("dist/other.js"), "other").unwrap();
        fs::write(workspace.root.join("dist/empty/other.js"), "other").unwrap();
        assert!(workspace.is_untouched());
    }

    /// Neither the size nor the modified time shows the change, and it follows
    /// the recording as closely as it can.
    #[test]
    fn output_rewritten_right_after_recording_is_touched() {
        let workspace = Workspace::new();
        let file = workspace.root.join(FILE);
        let files = [rel(FILE)];
        for _ in 0..200 {
            fs::write(&file, "built").unwrap();
            archive::create_output_archive(&workspace.root, &files, &[], &workspace.archive)
                .unwrap();
            rewrite(&file, "BUILT");
            assert!(!workspace.is_untouched());

            archive::extract_output_archive(&workspace.root, &workspace.archive).unwrap();
            assert_eq!(fs::read_to_string(&file).unwrap(), "built");
            rewrite(&file, "BUILT");
            assert!(!workspace.is_untouched());
        }
    }

    /// Another change could have the same time.
    #[test]
    fn output_is_only_settled_once_the_clock_moved_past_it() {
        let workspace = Workspace::new();
        let file = workspace.root.join(FILE);
        let now = FileVersion::of_path(&file).unwrap();
        let version = OutputVersion::of_path(&file).unwrap();
        assert!(!version.is_settled(&now));

        let recording = Recording::new(&workspace.archive);
        while !version.is_settled(&recording.read_clock().unwrap()) {}
    }

    #[test]
    fn replaced_or_changed_outputs_are_touched() {
        type Change = fn(&AbsolutePath, &AbsolutePath);
        let changes: [(&str, Change); 9] = [
            ("file removed", |file, _| fs::remove_file(file).unwrap()),
            ("file replaced by an equal one", |file, _| {
                let copy = file.with_extension("copy");
                fs::copy(file, &copy).unwrap();
                rewrite(&copy, "built");
                fs::rename(&copy, file).unwrap();
            }),
            ("file replaced by a folder", |file, _| {
                fs::remove_file(file).unwrap();
                fs::create_dir(file).unwrap();
            }),
            ("file replaced by a link to it", |file, _| {
                let moved = file.with_extension("moved");
                fs::rename(file, &moved).unwrap();
                #[cfg(unix)]
                std::os::unix::fs::symlink(&moved, file).unwrap();
                #[cfg(windows)]
                std::os::windows::fs::symlink_file(&moved, file).unwrap();
            }),
            ("modified time changed", |file, _| {
                let file = File::options().write(true).open(file).unwrap();
                file.set_times(FileTimes::new().set_modified(UNIX_EPOCH)).unwrap();
            }),
            ("file made read-only", |file, _| set_read_only(file)),
            ("folder removed", |_, folder| fs::remove_dir(folder).unwrap()),
            ("folder replaced by a file", |_, folder| {
                fs::remove_dir(folder).unwrap();
                fs::write(folder, "").unwrap();
            }),
            ("folder made read-only", |_, folder| set_read_only(folder)),
        ];
        for (name, change) in changes {
            let workspace = Workspace::new();
            let (file, folder) = (workspace.root.join(FILE), workspace.root.join(FOLDER));
            change(&file, &folder);
            assert!(!workspace.is_untouched(), "{name}");
            // So that Windows can remove them.
            for path in [&file, &folder] {
                if let Ok(metadata) = fs::symlink_metadata(path)
                    && !metadata.is_symlink()
                {
                    let mut permissions = metadata.permissions();
                    #[expect(
                        clippy::permissions_set_readonly_false,
                        reason = "the files are in a temporary folder"
                    )]
                    permissions.set_readonly(false);
                    fs::set_permissions(path, permissions).unwrap();
                }
            }
        }
    }

    fn set_read_only(path: &AbsolutePath) {
        let mut permissions = fs::metadata(path).unwrap().permissions();
        permissions.set_readonly(true);
        fs::set_permissions(path, permissions).unwrap();
    }

    #[test]
    fn link_with_another_target_is_touched() {
        let workspace = Workspace::new();
        let link = workspace.root.join("dist/link");
        let link_to = |target: &str| {
            let _ = fs::remove_file(&link);
            #[cfg(unix)]
            std::os::unix::fs::symlink(target, &link).unwrap();
            #[cfg(windows)]
            std::os::windows::fs::symlink_file(target, &link).unwrap();
        };
        link_to("a.js");
        workspace.archive(&workspace.archive, &[FILE, "dist/link"]);
        assert!(workspace.is_untouched());
        link_to("b.js");
        assert!(!workspace.is_untouched());

        workspace.restore();
        assert_eq!(fs::read_link(&link).unwrap().to_str(), Some("a.js"));
        assert!(workspace.is_untouched());
    }

    #[test]
    fn moved_workspace_is_untouched_but_a_copy_is_not() {
        let mut workspace = Workspace::new();
        let moved = workspace.root.with_extension("moved");
        fs::rename(&workspace.root, &moved).unwrap();
        assert!(!workspace.is_untouched());
        workspace.root = moved;
        assert!(workspace.is_untouched());

        let copy = workspace.root.with_extension("copy");
        fs::create_dir_all(copy.join(FOLDER)).unwrap();
        fs::copy(workspace.root.join(FILE), copy.join(FILE)).unwrap();
        workspace.root = copy;
        assert!(!workspace.is_untouched());
    }

    #[test]
    fn entries_with_the_same_output_do_not_vouch_for_each_other() {
        let workspace = Workspace::new();
        let file = workspace.root.join(FILE);
        fs::write(&file, "other").unwrap();
        let other_archive = workspace.archive.parent().unwrap().join("other.tar.zst");
        workspace.archive(&other_archive, &[FILE]);
        assert!(are_untouched(&workspace.root, &other_archive));
        assert!(!workspace.is_untouched());

        workspace.restore();
        assert_eq!(fs::read_to_string(&file).unwrap(), "built");
        assert!(workspace.is_untouched());
        assert!(!are_untouched(&workspace.root, &other_archive));
    }

    #[test]
    fn output_changed_while_restoring_leaves_no_record() {
        let workspace = Workspace::new();
        let file = workspace.root.join(FILE);
        let mut recording = Recording::new(&workspace.archive);
        recording.push(Some(rel(FILE)), OutputVersion::of_path(&file));
        rewrite(&file, "BUILT");
        recording.save_restored(&workspace.root, Duration::from_secs(60));
        assert!(!record_path(&workspace.archive).as_path().exists());
        assert!(!workspace.is_untouched());
    }

    #[test]
    fn output_without_a_version_leaves_no_record() {
        let workspace = Workspace::new();
        let mut recording = Recording::new(&workspace.archive);
        recording.push(Some(rel(FILE)), None);
        recording.push(Some(rel(FOLDER)), OutputVersion::of_path(&workspace.root.join(FOLDER)));
        recording.save();
        assert!(!workspace.is_untouched());
    }

    #[test]
    fn broken_record_is_ignored() {
        let workspace = Workspace::new();
        let path = record_path(&workspace.archive);
        let record = fs::read(&path).unwrap();
        let mut flipped = record.clone();
        *flipped.last_mut().unwrap() ^= 1;
        let zeros = vec![0; record.len()];
        for broken in [&[][..], &[0], &record[..8], &record[..record.len() - 1], &flipped, &zeros] {
            fs::write(&path, broken).unwrap();
            assert!(!workspace.is_untouched());
        }
        fs::write(&path, &record).unwrap();
        assert!(workspace.is_untouched());

        // A missing archive is reported by the restore.
        fs::remove_file(&workspace.archive).unwrap();
        assert!(!workspace.is_untouched());
    }

    #[test]
    fn removing_an_archive_removes_its_record() {
        let workspace = Workspace::new();
        remove_archive(&workspace.archive);
        assert_eq!(fs::read_dir(workspace.archive.parent().unwrap()).unwrap().count(), 0);
        remove_archive(&workspace.archive);
    }
}
