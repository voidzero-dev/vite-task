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

    /// Whether the file was written or replaced since `earlier`. Unlike a
    /// comparison, this leaves out changes of the metadata alone, such as a new
    /// hard link, other permissions or an extended attribute. A program that
    /// sets the old modification time after a write goes unnoticed, except on
    /// macOS file systems that count writes.
    pub(super) fn is_rewritten_since(&self, earlier: &Self) -> bool {
        self.0.is_rewritten_since(&earlier.0)
    }
}

#[cfg(test)]
mod tests {
    use std::fs;

    use vt_path::AbsolutePathBuf;

    use super::*;

    #[test]
    fn only_writes_count_as_rewriting() {
        let dir = tempfile::TempDir::new().unwrap();
        let file = |name: &str| AbsolutePathBuf::new(dir.path().join(name)).unwrap();
        let path = file("a.txt");
        fs::write(&path, "one").unwrap();
        let version = || FileVersion::of_path(&path).unwrap();

        let before = version();
        fs::hard_link(&path, file("link")).unwrap();
        let mut permissions = fs::metadata(&path).unwrap().permissions();
        permissions.set_readonly(true);
        fs::set_permissions(&path, permissions.clone()).unwrap();
        assert!(!version().is_rewritten_since(&before));
        #[expect(clippy::permissions_set_readonly_false, reason = "a test file")]
        permissions.set_readonly(false);
        fs::set_permissions(&path, permissions).unwrap();

        // The clock may not have advanced since `before`, but the size differs.
        fs::write(&path, "longer").unwrap();
        assert!(version().is_rewritten_since(&before));

        // A replacement can have the same size and modification time.
        let before = version();
        let modified = fs::metadata(&path).unwrap().modified().unwrap();
        fs::write(file("new"), "longer").unwrap();
        fs::File::options().write(true).open(file("new")).unwrap().set_modified(modified).unwrap();
        fs::rename(file("new"), &path).unwrap();
        assert!(version().is_rewritten_since(&before));
    }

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
