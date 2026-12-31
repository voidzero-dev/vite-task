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

use std::{fs::File, time::SystemTime};

use vt_path::AbsolutePath;

#[cfg(target_os = "macos")]
use self::macos as platform;
#[cfg(all(unix, not(target_os = "macos")))]
use self::unix as platform;
#[cfg(windows)]
use self::windows as platform;

/// Differs once a file's content, or the entries of a folder, have changed.
/// Each platform's module names the changes that can still go unnoticed.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) struct FileVersion(platform::Version);

impl FileVersion {
    /// The version of an open file, or `None` if there's no telling whether it
    /// changed.
    ///
    /// Look it up before reading the file. A lookup after the read would miss a
    /// write in between, and on Linux it's the lookup that makes the next
    /// change visible.
    pub(super) fn of_file(file: &File) -> Option<Self> {
        platform::of_file(file).map(Self)
    }

    /// The version of the file now at `path`, following links, or `None` if
    /// there is none or there's no telling whether it changed.
    pub(super) fn of_path(path: &AbsolutePath) -> Option<Self> {
        platform::of_path(path).map(Self)
    }

    /// When the file or folder last changed, or `None` if a later change might
    /// not show in the version.
    pub(super) fn changed(&self) -> Option<SystemTime> {
        self.0.changed()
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
