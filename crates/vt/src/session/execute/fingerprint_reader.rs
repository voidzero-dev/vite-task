//! Reads path fingerprints from the file system.
//!
//! Every fingerprint in a cache entry, and every one that an entry is checked
//! against, comes from here: those of explicit inputs, of inferred inputs, and
//! of what a task that just ran has read.

#[cfg(unix)]
use std::os::fd::AsFd as _;
use std::{
    collections::{BTreeMap, BTreeSet, VecDeque},
    fs::File,
    io::{self, BufRead as _},
    sync::Arc,
};

use dashmap::{DashMap, Entry};
use rustc_hash::FxBuildHasher;
use vt_path::AbsolutePath;
use vt_str::Str;

use super::{
    file_version::FileVersion,
    fingerprint::{DirEntryKind, DirListing, PathFingerprint, PathRead},
    hash::hash_file_content,
};

/// How many shards the map of reads has. A shard stays locked while a file is
/// read, which takes long for a big one, so there are enough of them that other
/// paths rarely wait for it. `DashMap`'s default is four per CPU.
const SHARD_COUNT: usize = 1024;

/// Reads the path fingerprints of one `vp run`.
///
/// The tasks of a workspace mostly share their inputs, so the same paths are
/// asked for over and over. A path is read again only if its version changed
/// since its last read: a task can rewrite a file that another one's lookup
/// has read.
#[derive(Debug)]
pub struct FingerprintReader {
    /// The last read of each path that can be reused. The entry is locked while
    /// the path is read, so tasks that ask for it meanwhile wait for the result
    /// instead of reading it too. The few paths in the same shard of the map
    /// wait as well.
    reads: DashMap<(Arc<AbsolutePath>, PathRead), LastRead, FxBuildHasher>,
    /// The reads of each folder that listed it, before the one in `reads`, the
    /// newest last. On Windows, where `reads` has no folders, the last one too.
    earlier_listings: DashMap<Arc<AbsolutePath>, VecDeque<LastRead>, FxBuildHasher>,
}

/// How many reads of a folder `earlier_listings` keeps. One is needed while a
/// task that saw the same listing runs, and another replaces it when the folder
/// has changed by the time that a lookup or a finished task reads it. That can
/// happen several times while a slow task runs next to others that each add
/// something to the package folder.
const EARLIER_LISTINGS: usize = 16;

#[derive(Debug)]
struct LastRead {
    fingerprint: PathFingerprint,
    /// The version of the file that was read.
    version: FileVersion,
    /// When a folder that was listed last changed, if a change after the read
    /// can't have given it the same time.
    changed: Option<i64>,
}

/// Why a path couldn't be read.
#[derive(Debug, thiserror::Error)]
pub enum ReadError {
    /// It couldn't be opened, for example because nothing is there, or it's
    /// neither a file nor a folder.
    #[error(transparent)]
    Open(io::Error),
    #[error(transparent)]
    Read(anyhow::Error),
}

impl Default for FingerprintReader {
    fn default() -> Self {
        Self {
            reads: DashMap::with_hasher_and_shard_amount(FxBuildHasher, SHARD_COUNT),
            earlier_listings: DashMap::with_hasher(FxBuildHasher),
        }
    }
}

impl FingerprintReader {
    /// The fingerprint of the file or folder at `path`. One that can't be
    /// opened counts as missing, as do pipes, sockets and devices, except that on Windows, where opening a folder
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
                    let clock = FileVersion::clock();
                    let version = FileVersion::of_path(path);
                    let fingerprint = process_directory(path.as_path(), path_read)?;
                    if let Some(version) = version
                        && FileVersion::of_path(path) == Some(version)
                    {
                        let changed = clock.and_then(|clock| version.changed_before(clock));
                        self.keep_listing(
                            path,
                            LastRead { fingerprint: fingerprint.clone(), version, changed },
                        );
                    }
                    return Ok(fingerprint);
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
    /// as files, the folder at `path`, unless it's unchanged since its last
    /// read.
    fn read(
        &self,
        path: &Arc<AbsolutePath>,
        path_read: PathRead,
    ) -> Result<PathFingerprint, ReadError> {
        let entry = self.reads.entry((Arc::clone(path), path_read));
        if let Entry::Occupied(last_read) = &entry
            && last_read.get().is_current(FileVersion::of_path(path))
        {
            return Ok(last_read.get().fingerprint.clone());
        }

        let file = open_without_waiting(path).map_err(ReadError::Open)?;
        let clock = if path_read.read_dir_entries { FileVersion::clock() } else { None };
        let version = FileVersion::of_file(&file);
        // Files and folders mostly have a version, so few are looked up here.
        #[cfg(unix)]
        if version.is_none() {
            check_is_file_or_folder(&file).map_err(ReadError::Open)?;
        }
        let fingerprint = read_opened(&file, path, path_read).map_err(ReadError::Read)?;
        // If the file changed while it was read, the fingerprint belongs to
        // neither version. An older read can stay: its version doesn't match
        // anymore.
        if let Some(version) = version
            && FileVersion::of_file(&file) == Some(version)
        {
            let changed = clock.and_then(|clock| version.changed_before(clock));
            let last_read = LastRead { fingerprint: fingerprint.clone(), version, changed };
            match entry {
                Entry::Occupied(mut entry) => {
                    let earlier = entry.insert(last_read);
                    self.keep_listing(path, earlier);
                }
                Entry::Vacant(entry) => {
                    entry.insert(last_read);
                }
            }
        }
        Ok(fingerprint)
    }

    /// Keep `read`, a read of `path`, for [`Self::with_listing`].
    fn keep_listing(&self, path: &Arc<AbsolutePath>, read: LastRead) {
        if read.changed.is_none() {
            return;
        }
        let mut listings = self.earlier_listings.entry(Arc::clone(path)).or_default();
        // Windows lists an unchanged folder again.
        listings.retain(|listing| listing.version != read.version);
        if listings.len() == EARLIER_LISTINGS {
            listings.pop_front();
        }
        listings.push_back(read);
    }

    /// List the folder at `path` for [`Self::with_listing`], unless it's
    /// unchanged since it was listed last. One that can't be listed is left out.
    pub fn list_folder(&self, path: &Arc<AbsolutePath>) {
        let path_read = PathRead { read_dir_entries: true };
        let version = FileVersion::of_path(path);
        let is_listed = |read: &LastRead| read.is_current(version);
        if self.reads.get(&(Arc::clone(path), path_read)).is_some_and(|read| is_listed(&read))
            || self
                .earlier_listings
                .get(path)
                .is_some_and(|listings| listings.back().is_some_and(is_listed))
        {
            return;
        }
        let _ = self.fingerprint_path(path, path_read);
    }

    /// Calls `f` with the entries that the folder at `path` had when `changed`
    /// was the last time it had changed. Returns `false` if they aren't known.
    pub fn with_listing(
        &self,
        path: &Arc<AbsolutePath>,
        changed: i64,
        f: impl FnOnce(&BTreeMap<Str, DirEntryKind>),
    ) -> bool {
        let key = (Arc::clone(path), PathRead { read_dir_entries: true });
        if let Some(read) = self.reads.get(&key)
            && let Some(entries) = read.entries_at(changed)
        {
            f(entries);
            return true;
        }
        if let Some(listings) = self.earlier_listings.get(path)
            && let Some(entries) = listings.iter().find_map(|read| read.entries_at(changed))
        {
            f(entries);
            return true;
        }
        false
    }
}

impl LastRead {
    /// Whether the read can be reused for the file that has `version` now. A
    /// folder that had changed right before it was listed is listed once more,
    /// since only a listing with a [`Self::changed`] tells what a task saw.
    fn is_current(&self, version: Option<FileVersion>) -> bool {
        version == Some(self.version)
            && (self.changed.is_some()
                || !matches!(self.fingerprint, PathFingerprint::Folder(Some(_)))
                || FileVersion::clock()
                    .and_then(|clock| self.version.changed_before(clock))
                    .is_none())
    }

    /// The entries that were read, if `changed` was the last time that the
    /// folder had changed.
    fn entries_at(&self, changed: i64) -> Option<&BTreeMap<Str, DirEntryKind>> {
        match &self.fingerprint {
            PathFingerprint::Folder(Some(listing)) if self.changed == Some(changed) => {
                Some(&listing.entries)
            }
            _ => None,
        }
    }
}

/// Open `path` for reading. Unlike `File::open`, this returns right away for a
/// named pipe that no program is writing to.
#[cfg(unix)]
fn open_without_waiting(path: &AbsolutePath) -> io::Result<File> {
    use std::os::unix::fs::OpenOptionsExt as _;

    use nix::fcntl::OFlag;

    let opened =
        File::options().read(true).custom_flags(OFlag::O_NONBLOCK.bits()).open(path.as_path());
    match opened {
        // On Linux, another program has a lease on the file, which only regular
        // files can have. It gives the lease up once asked, so wait for that.
        Err(err) if err.kind() == io::ErrorKind::WouldBlock => File::open(path.as_path()),
        opened => opened,
    }
}

/// Open `path` for reading. Windows has no named pipes among its files.
#[cfg(windows)]
fn open_without_waiting(path: &AbsolutePath) -> io::Result<File> {
    File::open(path.as_path())
}

/// Fail for a pipe or a device. Reading one may never end, and takes away what
/// another program was meant to read.
#[cfg(unix)]
fn check_is_file_or_folder(file: &File) -> io::Result<()> {
    let metadata = file.metadata()?;
    if metadata.is_file() || metadata.is_dir() {
        return Ok(());
    }
    Err(io::Error::new(io::ErrorKind::Unsupported, "neither a file nor a folder"))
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
    use std::fs::{self, FileTimes};

    use tempfile::TempDir;

    use super::*;

    const CONTENT: PathRead = PathRead { read_dir_entries: false };
    const ENTRIES: PathRead = PathRead { read_dir_entries: true };
    /// Not the fingerprint of anything in these tests, so a call that returns
    /// it didn't read the path.
    const REUSED: PathFingerprint = PathFingerprint::FileContentHash(0);

    fn path_in(dir: &TempDir, name: &str) -> Arc<AbsolutePath> {
        AbsolutePath::new(dir.path()).unwrap().join(name).into()
    }

    /// Read `path`, and make later calls that reuse the read return [`REUSED`].
    fn read_and_mark(reader: &FingerprintReader, path: &Arc<AbsolutePath>) -> PathFingerprint {
        let fingerprint = reader.fingerprint_path(path, CONTENT).unwrap();
        reader.reads.get_mut(&(Arc::clone(path), CONTENT)).unwrap().fingerprint = REUSED;
        fingerprint
    }

    #[test]
    fn unchanged_file_is_read_once() {
        let dir = TempDir::new().unwrap();
        let path = path_in(&dir, "a.txt");
        fs::write(&*path, "one").unwrap();

        let reader = FingerprintReader::default();
        assert_ne!(read_and_mark(&reader, &path), REUSED);
        assert_eq!(reader.fingerprint_path(&path, CONTENT).unwrap(), REUSED);
        // Explicit and inferred inputs share reads.
        assert_eq!(reader.hash_file(&path).unwrap(), 0);
    }

    /// Until then, another change could have the same time as the last one.
    #[test]
    fn folder_listed_as_it_changed_is_listed_again_once_the_clock_ticks() {
        let dir = TempDir::new().unwrap();
        let path = path_in(&dir, "pkg");
        fs::create_dir(&*path).unwrap();
        fs::write(path.join("a.txt"), "").unwrap();
        let reader = FingerprintReader::default();
        let changed = FileVersion::of_path(&path).unwrap().change_time().unwrap();
        reader.fingerprint_path(&path, ENTRIES).unwrap();
        // As if the clock hadn't ticked since the change, which depends on timing.
        for mut read in reader.reads.iter_mut() {
            read.changed = None;
        }
        reader.earlier_listings.clear();
        assert!(!reader.with_listing(&path, changed, |_| {}));

        while FileVersion::of_path(&path)
            .unwrap()
            .changed_before(FileVersion::clock().unwrap())
            .is_none()
        {}
        reader.list_folder(&path);
        let mut names = Vec::new();
        assert!(reader.with_listing(&path, changed, |entries| {
            names.extend(entries.keys().cloned());
        }));
        assert_eq!(names, ["a.txt"]);
    }

    /// Neither the size nor the modified time shows the change.
    #[test]
    fn file_rewritten_with_same_size_and_modified_time_is_read_again() {
        let dir = TempDir::new().unwrap();
        let path = path_in(&dir, "a.txt");
        fs::write(&*path, "one").unwrap();
        let modified = fs::metadata(&*path).unwrap().modified().unwrap();

        let reader = FingerprintReader::default();
        let first = read_and_mark(&reader, &path);
        let version = FileVersion::of_path(&path).unwrap();
        // The first writes can fall in the same clock tick as the one above.
        while FileVersion::of_path(&path) == Some(version) {
            fs::write(&*path, "two").unwrap();
            let file = File::options().write(true).open(&*path).unwrap();
            file.set_times(FileTimes::new().set_modified(modified)).unwrap();
        }
        let second = reader.fingerprint_path(&path, CONTENT).unwrap();
        assert_ne!(second, REUSED);
        assert_ne!(second, first);
    }

    #[test]
    fn replaced_or_removed_file_is_read_again() {
        let dir = TempDir::new().unwrap();
        let (path, other) = (path_in(&dir, "a.txt"), path_in(&dir, "b.txt"));
        fs::write(&*path, "one").unwrap();
        fs::write(&*other, "two").unwrap();

        let reader = FingerprintReader::default();
        read_and_mark(&reader, &path);
        fs::rename(&*other, &*path).unwrap();
        assert_ne!(reader.fingerprint_path(&path, CONTENT).unwrap(), REUSED);
        fs::remove_file(&*path).unwrap();
        assert_eq!(reader.fingerprint_path(&path, CONTENT).unwrap(), PathFingerprint::NotFound);
        fs::write(&*path, "one").unwrap();
        assert_ne!(reader.fingerprint_path(&path, CONTENT).unwrap(), PathFingerprint::NotFound);
    }

    #[test]
    fn folder_is_listed_again_after_an_entry_is_added() {
        let dir = TempDir::new().unwrap();
        let path = path_in(&dir, "folder");
        fs::create_dir(&*path).unwrap();
        let reader = FingerprintReader::default();
        let entries = || match reader.fingerprint_path(&path, ENTRIES).unwrap() {
            PathFingerprint::Folder(Some(listing)) => listing.entries.len(),
            fingerprint => panic!("expected a listing, got {fingerprint:?}"),
        };

        assert_eq!(entries(), 0);
        let version = FileVersion::of_path(&path).unwrap();
        let mut added = 0;
        // As above, the first entries can be added in the same clock tick.
        // Windows lists folders every time.
        while added == 0 || (cfg!(unix) && FileVersion::of_path(&path) == Some(version)) {
            fs::write(path.join(vt_str::format!("{added}")).as_path(), "").unwrap();
            added += 1;
        }
        assert_eq!(entries(), added);
    }

    /// A path that can't be opened is missing to a task that looked for it, but
    /// an explicit input that can't be opened fails the lookup.
    #[test]
    fn only_hash_file_fails_on_a_path_that_cannot_be_opened() {
        let dir = TempDir::new().unwrap();
        let dir = Arc::<AbsolutePath>::from(AbsolutePath::new(dir.path()).unwrap());
        let reader = FingerprintReader::default();

        // Longer than any file system allows.
        let path = Arc::<AbsolutePath>::from(dir.join("a".repeat(300)));
        assert!(matches!(reader.hash_file(&path), Err(ReadError::Open(_))));
        assert_eq!(reader.fingerprint_path(&path, CONTENT).unwrap(), PathFingerprint::NotFound);

        assert!(reader.hash_file(&dir).is_err());
        assert_eq!(reader.fingerprint_path(&dir, CONTENT).unwrap(), PathFingerprint::Folder(None));
    }

    /// Opening the pipe as a file would wait forever for a program to write to
    /// it, and reading the device would never end.
    #[cfg(unix)]
    #[test]
    fn pipes_and_devices_are_not_read() {
        let dir = TempDir::new().unwrap();
        let (pipe, device) = (path_in(&dir, "pipe"), path_in(&dir, "device"));
        nix::unistd::mkfifo(pipe.as_path(), nix::sys::stat::Mode::S_IRWXU).unwrap();
        std::os::unix::fs::symlink("/dev/zero", &*device).unwrap();

        let reader = FingerprintReader::default();
        for path in [pipe, device] {
            for path_read in [CONTENT, ENTRIES] {
                let fingerprint = reader.fingerprint_path(&path, path_read).unwrap();
                assert_eq!(fingerprint, PathFingerprint::NotFound);
            }
            assert!(matches!(reader.hash_file(&path), Err(ReadError::Open(_))));
        }
    }
}
