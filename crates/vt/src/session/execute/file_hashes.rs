//! Share large file hashes across cache checks in one execution. A path or
//! timestamp alone cannot tell us whether a previous task replaced the file.

use std::{fs::File, io, num::NonZeroU32, sync::Mutex};

use rustc_hash::FxHashMap;

#[derive(Clone, Copy, Debug, Eq, Hash, PartialEq)]
struct FileId {
    device: u64,
    inode: u64,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
struct Version {
    id: FileId,
    generation: NonZeroU32,
    size: u64,
}

#[derive(Debug)]
struct Entry {
    // Pin the object so its ID can't be recycled while we remember its hash.
    _file: File,
    version: Version,
    hash: u64,
}

// Bound both memory and open descriptors. When full, hash other files normally.
const MAX_FILES: usize = 32;

#[derive(Default, Debug)]
pub struct FileHashes {
    entries: Mutex<FxHashMap<FileId, Entry>>,
}

impl FileHashes {
    /// The caller has just opened this path and has not read any bytes yet.
    /// A missing version always takes the ordinary fingerprinting path.
    pub(super) fn try_hash(&self, file: &File, capacity: usize) -> Option<io::Result<u64>> {
        let before = version(file)?;
        Some(self.get_or_hash(
            file,
            before,
            || version(file),
            || super::hash::hash_content(io::BufReader::with_capacity(capacity, file)),
        ))
    }

    fn get_or_hash(
        &self,
        file: &File,
        before: Version,
        current: impl FnOnce() -> Option<Version>,
        read: impl FnOnce() -> io::Result<u64>,
    ) -> io::Result<u64> {
        {
            let entries = self.entries.lock().unwrap();
            if let Some(entry) = entries.get(&before.id)
                && entry.version == before
            {
                return Ok(entry.hash);
            }
        }

        // Never hold the lock over a read. Overlapping misses may both hash,
        // but only a complete, stable read is eligible for subsequent checks.
        let hash = read()?;
        if current() == Some(before) {
            let mut entries = self.entries.lock().unwrap();
            if let Some(entry) = entries.get_mut(&before.id) {
                entry.version = before;
                entry.hash = hash;
            } else if entries.len() < MAX_FILES
                && let Ok(handle) = file.try_clone()
            {
                entries.insert(before.id, Entry { _file: handle, version: before, hash });
            }
        }
        Ok(hash)
    }
}

#[cfg(not(target_os = "macos"))]
fn version(_: &File) -> Option<Version> {
    None
}

#[cfg(target_os = "macos")]
fn version(file: &File) -> Option<Version> {
    use std::os::{fd::AsRawFd, unix::fs::MetadataExt};

    use nix::libc;

    const ATTRS: u32 = libc::ATTR_CMN_RETURNED_ATTRS | libc::ATTR_CMN_GEN_COUNT;

    let metadata = file.metadata().ok()?;
    if !metadata.is_file() || metadata.len() < 128 * 1024 {
        return None;
    }

    // The data and resource forks can have identical IDs, sizes and generation
    // counts. Check the resolved descriptor path, including for symlink aliases.
    let mut path = [0u8; libc::PATH_MAX as usize];
    // SAFETY: F_GETPATH writes at most PATH_MAX bytes into this live buffer.
    if unsafe { libc::fcntl(file.as_raw_fd(), libc::F_GETPATH, path.as_mut_ptr()) } != 0 {
        return None;
    }
    let path = std::ffi::CStr::from_bytes_until_nul(&path).ok()?.to_bytes();
    if path.ends_with(b"/..namedfork/rsrc") {
        return None;
    }

    // getattrlist(2) guarantees equal data only for equal, nonzero generation
    // counts of the same object. A writable mapping can make the count invalid.
    let mut request = libc::attrlist {
        bitmapcount: libc::ATTR_BIT_MAP_COUNT,
        reserved: 0,
        commonattr: ATTRS,
        volattr: 0,
        dirattr: 0,
        fileattr: 0,
        forkattr: 0,
    };
    // The result contains a length, five returned attribute masks and the count.
    let mut result = [0u32; 7];
    let size = size_of_val(&result);
    // SAFETY: Both pointers are valid for the duration of the call. The buffer
    // size is in bytes and all returned words are checked before use.
    let status = unsafe {
        libc::fgetattrlist(
            file.as_raw_fd(),
            (&raw mut request).cast(),
            result.as_mut_ptr().cast(),
            size,
            libc::FSOPT_ATTR_CMN_EXTENDED,
        )
    };
    if status != 0 || result[0] as usize != size || result[1] != ATTRS {
        return None;
    }
    Some(Version {
        id: FileId { device: metadata.dev(), inode: metadata.ino() },
        generation: NonZeroU32::new(result[6])?,
        size: metadata.len(),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sample(generation: u32) -> Version {
        Version {
            id: FileId { device: 1, inode: 2 },
            generation: NonZeroU32::new(generation).unwrap(),
            size: 256 * 1024,
        }
    }

    #[test]
    fn retain_a_real_file_only_when_the_filesystem_reports_a_version() {
        let tmp = tempfile::NamedTempFile::new().unwrap();
        tmp.as_file().set_len(256 * 1024).unwrap();
        let file = File::open(tmp.path()).unwrap();
        let hashes = FileHashes::default();
        let observed = version(&file);
        let hash = hashes.try_hash(&file, 8192).transpose().unwrap();
        if let Some(v) = observed {
            let saved = hashes.entries.lock().unwrap()[&v.id].hash;
            assert_eq!(Some(saved), hash);
        } else {
            assert!(hash.is_none());
            assert!(hashes.entries.lock().unwrap().is_empty());
        }
    }

    #[test]
    fn only_reuse_a_complete_read_of_the_same_version() {
        let file = tempfile::tempfile().unwrap();
        let hashes = FileHashes::default();
        let (first, next) = (sample(1), sample(2));
        for after in [None, Some(next)] {
            hashes.get_or_hash(&file, first, || after, || Ok(1)).unwrap();
            assert!(hashes.entries.lock().unwrap().is_empty());
        }
        assert!(
            hashes
                .get_or_hash(&file, first, || Some(first), || Err(io::Error::other("failed read")))
                .is_err()
        );
        let read = |version, hash| {
            hashes.get_or_hash(&file, version, || Some(version), || Ok(hash)).unwrap()
        };
        assert_eq!(read(first, 42), 42);
        assert_eq!(
            hashes.get_or_hash(&file, first, || unreachable!(), || unreachable!()).unwrap(),
            42
        );
        assert_eq!(read(next, 43), 43);
        let replaced = Version { id: FileId { device: 1, inode: 3 }, ..next };
        assert_eq!(read(replaced, 44), 44);
        assert_eq!(read(Version { size: 123, ..next }, 45), 45);
    }

    #[test]
    fn bound_retained_files_without_skipping_new_inputs() {
        let hashes = FileHashes::default();
        let file = tempfile::tempfile().unwrap();
        for inode in 0..=MAX_FILES as u64 {
            let version = Version { id: FileId { device: 1, inode }, ..sample(1) };
            assert_eq!(
                hashes.get_or_hash(&file, version, || Some(version), || Ok(inode)).unwrap(),
                inode
            );
        }
        assert_eq!(hashes.entries.lock().unwrap().len(), MAX_FILES);
    }
}
