//! Reads path fingerprints from the file system.
//!
//! Every fingerprint in a cache entry, and every one that an entry is checked
//! against, comes from here: those of explicit inputs, of inferred inputs, and
//! of what a task that just ran has read.

#[cfg(unix)]
use std::os::fd::AsFd as _;
use std::{
    collections::{BTreeMap, BTreeSet},
    fs::File,
    io::{self, BufRead as _},
    sync::Arc,
};

use vt_path::AbsolutePath;
use vt_str::Str;

use super::{
    fingerprint::{DirEntryKind, DirListing, PathFingerprint, PathRead},
    hash::hash_file_content,
};

/// Reads the path fingerprints of one `vp run`.
#[derive(Debug, Default)]
pub struct FingerprintReader {}

/// Why a path couldn't be read.
#[derive(Debug, thiserror::Error)]
pub enum ReadError {
    /// It couldn't be opened, for example because nothing is there.
    #[error(transparent)]
    Open(io::Error),
    #[error(transparent)]
    Read(anyhow::Error),
}

impl FingerprintReader {
    /// The fingerprint of the file or folder at `path`. One that can't be
    /// opened counts as missing, except that on Windows, where opening a folder
    /// as a file fails, one that fails that way is read as a folder.
    ///
    /// # Errors
    ///
    /// Returns an error if the file or folder can't be read.
    pub fn fingerprint_path(
        &self,
        path: &Arc<AbsolutePath>,
        path_read: PathRead,
    ) -> anyhow::Result<PathFingerprint> {
        match self.read(path, path_read) {
            Ok(fingerprint) => Ok(fingerprint),
            Err(ReadError::Read(err)) => Err(err),
            Err(ReadError::Open(err)) => {
                #[cfg(windows)]
                if may_be_folder(path, &err) {
                    return process_directory(path.as_path(), path_read);
                }
                if err.kind() != io::ErrorKind::NotFound {
                    tracing::trace!(
                        "Uncommon error when opening {} for fingerprinting: {}",
                        path.as_path().display(),
                        err
                    );
                }
                Ok(PathFingerprint::NotFound)
            }
        }
    }

    /// The hash of the content of the file at `path`, as in
    /// [`PathFingerprint::FileContentHash`].
    ///
    /// # Errors
    ///
    /// Returns an error if `path` can't be opened or read, or isn't a file.
    pub fn hash_file(&self, path: &Arc<AbsolutePath>) -> Result<u64, ReadError> {
        match self.read(path, PathRead { read_dir_entries: false })? {
            PathFingerprint::FileContentHash(hash) => Ok(hash),
            PathFingerprint::Folder(_) | PathFingerprint::NotFound => {
                Err(ReadError::Read(io::Error::from(io::ErrorKind::IsADirectory).into()))
            }
        }
    }

    /// Open and read the file or, except on Windows, which doesn't open folders
    /// as files, the folder at `path`.
    #[expect(clippy::unused_self, reason = "callers share one reader, so that it can share reads")]
    fn read(
        &self,
        path: &Arc<AbsolutePath>,
        path_read: PathRead,
    ) -> Result<PathFingerprint, ReadError> {
        let file = File::open(path.as_path()).map_err(ReadError::Open)?;
        read_opened(&file, path, path_read).map_err(ReadError::Read)
    }
}

/// Fingerprint what was opened at `path`.
fn read_opened(
    file: &File,
    path: &AbsolutePath,
    path_read: PathRead,
) -> anyhow::Result<PathFingerprint> {
    let mut reader = io::BufReader::new(file);
    if let Err(io_err) = reader.fill_buf() {
        if io_err.kind() != io::ErrorKind::IsADirectory {
            return Err(io_err.into());
        }
        // Is a directory on Unix - use the optimized nix implementation
        #[cfg(unix)]
        {
            return process_directory_unix(file, path_read);
        }
        #[cfg(windows)]
        {
            return process_directory(path.as_path(), path_read);
        }
    }
    Ok(PathFingerprint::FileContentHash(hash_file_content(path, reader)?))
}

/// Whether `path`, which `File::open` failed to open with `err`, may be a
/// folder.
#[cfg(windows)]
fn may_be_folder(path: &AbsolutePath, err: &io::Error) -> bool {
    // On Windows, File::open fails specifically for directories with PermissionDenied
    err.kind() == io::ErrorKind::PermissionDenied
        // On Windows, paths with trailing backslash (from joining empty path)
        // fail with NotFound (error code 3). Try as directory in this case.
        || (err.raw_os_error() == Some(3)
            && path.as_path().to_string_lossy().ends_with('\\'))
}

/// Check if a directory entry should be ignored in fingerprinting
const fn should_ignore_entry(name: &[u8]) -> bool {
    matches!(name, b"." | b".." | b".DS_Store")
}

/// Process a directory on Windows using `std::fs::read_dir`
#[cfg(windows)]
#[expect(clippy::disallowed_types, reason = "Windows fallback uses std::path::Path directly")]
fn process_directory(
    path: &std::path::Path,
    path_read: PathRead,
) -> anyhow::Result<PathFingerprint> {
    if !path_read.read_dir_entries {
        return Ok(PathFingerprint::Folder(None));
    }

    let mut entries = BTreeMap::new();
    for entry in std::fs::read_dir(path)? {
        let entry = entry?;
        let name = entry.file_name();
        let name_bytes = name.as_encoded_bytes();

        if should_ignore_entry(name_bytes) {
            continue;
        }

        let file_type = entry.file_type()?;
        let kind = if file_type.is_file() {
            DirEntryKind::File
        } else if file_type.is_dir() {
            DirEntryKind::Dir
        } else {
            DirEntryKind::Symlink
        };

        let name_str = name.to_string_lossy();
        entries.insert(Str::from(name_str.as_ref()), kind);
    }

    Ok(PathFingerprint::Folder(Some(DirListing { entries, ignored_entries: BTreeSet::new() })))
}

/// Process a directory on Unix using nix for efficiency
#[cfg(unix)]
fn process_directory_unix(file: &File, path_read: PathRead) -> anyhow::Result<PathFingerprint> {
    if !path_read.read_dir_entries {
        return Ok(PathFingerprint::Folder(None));
    }

    let fd = file.as_fd();
    let mut dir = nix::dir::Dir::from_fd(fd.try_clone_to_owned()?)?;

    let mut entries = BTreeMap::new();
    for entry in dir.iter() {
        let entry = entry?;
        let name = entry.file_name().to_bytes();

        if should_ignore_entry(name) {
            continue;
        }

        let kind = match entry.file_type() {
            Some(nix::dir::Type::Directory) => DirEntryKind::Dir,
            Some(nix::dir::Type::Symlink) => DirEntryKind::Symlink,
            // Treat files and other types as files for fingerprinting
            Some(_) => DirEntryKind::File,
            // The file system doesn't report entry types: stat the entry
            // without following a symlink, as std does, so this agrees with
            // `Rebuildable`'s folder climb.
            None => {
                use nix::{
                    fcntl::AtFlags,
                    sys::stat::{SFlag, fstatat},
                };

                let stat = fstatat(fd, entry.file_name(), AtFlags::AT_SYMLINK_NOFOLLOW)?;
                let file_type = SFlag::from_bits_truncate(stat.st_mode) & SFlag::S_IFMT;
                if file_type == SFlag::S_IFDIR {
                    DirEntryKind::Dir
                } else if file_type == SFlag::S_IFLNK {
                    DirEntryKind::Symlink
                } else {
                    DirEntryKind::File
                }
            }
        };

        #[expect(
            clippy::disallowed_types,
            reason = "from_utf8_lossy returns Cow referencing String"
        )]
        let name_str = String::from_utf8_lossy(name);
        entries.insert(Str::from(name_str.as_ref()), kind);
    }

    Ok(PathFingerprint::Folder(Some(DirListing { entries, ignored_entries: BTreeSet::new() })))
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A path that can't be opened is missing to a task that looked for it, but
    /// an explicit input that can't be opened fails the lookup.
    #[test]
    fn only_hash_file_fails_on_a_path_that_cannot_be_opened() {
        let dir = tempfile::TempDir::new().unwrap();
        let dir = Arc::<AbsolutePath>::from(AbsolutePath::new(dir.path()).unwrap());
        let reader = FingerprintReader::default();
        let content = PathRead { read_dir_entries: false };

        // Longer than any file system allows.
        let path = Arc::<AbsolutePath>::from(dir.join("a".repeat(300)));
        assert!(matches!(reader.hash_file(&path), Err(ReadError::Open(_))));
        assert_eq!(reader.fingerprint_path(&path, content).unwrap(), PathFingerprint::NotFound);

        assert!(reader.hash_file(&dir).is_err());
        assert_eq!(reader.fingerprint_path(&dir, content).unwrap(), PathFingerprint::Folder(None));
    }
}
