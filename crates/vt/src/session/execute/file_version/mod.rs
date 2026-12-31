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

use std::fs::File;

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

    /// The clock that file systems take times from, for [`Self::changed_before`].
    pub(super) fn clock() -> Option<i64> {
        platform::clock()
    }

    /// When the file last changed, as fspy reports it for the folders a program
    /// lists.
    pub(super) fn change_time(self) -> Option<i64> {
        platform::change_time(self.0)
    }

    /// [`Self::change_time`], or `None` if a change since `clock`, an earlier
    /// [`Self::clock`], may have the same time: the clock ticks every 1 to 16
    /// milliseconds, and two changes within a tick have the same one.
    pub(super) fn changed_before(self, clock: i64) -> Option<i64> {
        // Some file systems keep times in units of 10 milliseconds or more.
        self.change_time()
            .filter(|changed| *changed < clock && changed % platform::TEN_MILLISECONDS != 0)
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

    /// A change in the tick of the clock in which the lookup is made could have
    /// the same time as the last one.
    #[test]
    fn change_counts_only_once_the_clock_has_ticked() {
        let dir = tempfile::TempDir::new().unwrap();
        let path = AbsolutePathBuf::new(dir.path().to_path_buf()).unwrap();
        let version = FileVersion::of_path(&path).unwrap();
        let changed = version.change_time().unwrap();
        assert_eq!(version.changed_before(changed), None);
        assert_eq!(version.changed_before(changed + 1), Some(changed));

        while version.changed_before(FileVersion::clock().unwrap()).is_none() {}
        fs::write(path.join("a.txt"), "").unwrap();
        assert_ne!(FileVersion::of_path(&path).unwrap().change_time(), Some(changed));
    }
}
