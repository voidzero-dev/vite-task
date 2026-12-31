//! Tells whether a file changed without reading it.
//!
//! What that takes differs between platforms and file systems, and stays in
//! here: the rest of the crate only compares versions.

#[cfg(target_os = "macos")]
mod macos;
#[cfg(unix)]
mod unix;
#[cfg(windows)]
mod windows;

use std::{
    fs::{File, Metadata},
    io,
};

use vt_path::AbsolutePath;
use wincode::{SchemaRead, SchemaWrite};

#[cfg(target_os = "macos")]
use self::macos as platform;
#[cfg(all(unix, not(target_os = "macos")))]
use self::unix as platform;
#[cfg(windows)]
use self::windows as platform;

/// Differs once a file's content, or the entries of a folder, have changed.
/// Each platform's module names the changes that can still go unnoticed.
#[derive(Debug, Clone, Copy, PartialEq, Eq, SchemaWrite, SchemaRead)]
pub struct FileVersion(platform::Version);

impl FileVersion {
    /// The version of an open file, or `None` if there's no telling whether it
    /// changed.
    ///
    /// Look it up before reading the file. A lookup after the read would miss a
    /// write in between, and on Linux it's the lookup that makes the next
    /// change visible.
    pub fn of_file(file: &File) -> Option<Self> {
        platform::of_file(file).map(Self)
    }

    /// The version of the file now at `path`, following links, or `None` if
    /// there is none or there's no telling whether it changed.
    pub fn of_path(path: &AbsolutePath) -> Option<Self> {
        platform::of_path(path).map(Self)
    }

    /// The metadata of what is at `path`, without following links, and its
    /// version if it's a file that has one.
    ///
    /// # Errors
    ///
    /// Returns an error if the metadata can't be looked up, for example because
    /// nothing is there.
    pub fn with_metadata(path: &AbsolutePath) -> io::Result<(Metadata, Option<Self>)> {
        let (metadata, version) = platform::with_metadata(path)?;
        Ok((metadata, version.map(Self)))
    }

    /// Whether the file last changed before the one with the version `later`
    /// did, by the clock of the file system that holds both. `false` if they
    /// are in different ones.
    ///
    /// Once a file system has given out a later time, no change can go
    /// unnoticed for falling into the same tick of its clock.
    #[cfg_attr(
        windows,
        expect(clippy::missing_const_for_fn, reason = "it can't be const on other platforms")
    )]
    pub fn is_older_than(&self, later: &Self) -> bool {
        self.0.is_older_than(&later.0)
    }

    /// Whether versions of files in the file system that holds `path` can be
    /// kept for a later run: every change by a program that opens a file later
    /// must give it another version. Each platform's module says where that is
    /// so.
    #[cfg_attr(
        windows,
        expect(clippy::missing_const_for_fn, reason = "it can't be const on other platforms")
    )]
    pub fn can_be_kept(path: &AbsolutePath) -> bool {
        platform::can_be_kept(path)
    }

    /// Whether some program may still write to `file`, which is open for
    /// reading, without another version showing it: one that has it open for
    /// writing, or in a memory map.
    #[cfg_attr(
        not(target_os = "linux"),
        expect(clippy::missing_const_for_fn, reason = "it can't be const on Linux")
    )]
    pub fn may_have_writer(file: &File) -> bool {
        platform::may_have_writer(file)
    }
}

#[cfg(test)]
mod tests {
    use std::fs;

    use vt_path::AbsolutePathBuf;

    use super::*;

    /// The two ways to look a version up must agree, or no read is ever reused.
    #[test]
    fn open_file_and_its_path_have_the_same_version() {
        let dir = tempfile::TempDir::new().unwrap();
        let path = AbsolutePathBuf::new(dir.path().join("a.txt")).unwrap();
        fs::write(&path, "one").unwrap();

        let version = FileVersion::of_file(&File::open(&path).unwrap());
        assert!(version.is_some());
        assert_eq!(FileVersion::of_path(&path), version);
    }
}
