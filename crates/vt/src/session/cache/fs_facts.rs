//! What the file system tells about a file besides its size and
//! modification time: which file it is, and when it was made.
//!
//! The cache tells from them whether a run made a file or changed one that
//! was there before it (see [`super::state`]). Everything here reads the
//! file system. The rules that use the answers take them as plain facts.

use std::time::{Duration, Instant, SystemTime};

use vt_path::AbsolutePath;
use wincode::{SchemaRead, SchemaWrite};

/// Which file a path names: the device and inode on Unix, the volume's
/// serial number and the file's index on Windows.
///
/// A file that is removed and made again under its name is another file.
/// APFS and NTFS give it another id. ext4 may hand it the inode of the file
/// that was just removed, so two equal ids prove nothing: only a difference
/// tells that the file was replaced.
#[derive(Debug, Clone, Copy, PartialEq, Eq, SchemaWrite, SchemaRead)]
pub struct FileId {
    volume: u64,
    file: u64,
}

impl FileId {
    /// The id of the file behind `metadata`, where the platform's metadata
    /// holds it, which saves [`Self::of`] another call.
    #[cfg(unix)]
    #[must_use]
    #[expect(clippy::unnecessary_wraps, reason = "the metadata of other platforms holds no id")]
    pub fn in_metadata(metadata: &std::fs::Metadata) -> Option<Self> {
        use std::os::unix::fs::MetadataExt as _;

        Some(Self { volume: metadata.dev(), file: metadata.ino() })
    }

    /// The id of the file behind `metadata`, where the platform's metadata
    /// holds it, which saves [`Self::of`] another call.
    #[cfg(not(unix))]
    #[must_use]
    pub const fn in_metadata(_metadata: &std::fs::Metadata) -> Option<Self> {
        None
    }

    /// The id of the file, link or folder at `path`, read without following
    /// a link. `None` if nothing is there or the id can't be read.
    #[cfg(unix)]
    #[must_use]
    pub fn of(path: &AbsolutePath) -> Option<Self> {
        Self::in_metadata(&std::fs::symlink_metadata(path.as_path()).ok()?)
    }

    /// The id of the file, link or folder at `path`, read without following
    /// a link. `None` if nothing is there or the id can't be read.
    #[cfg(windows)]
    #[must_use]
    pub fn of(path: &AbsolutePath) -> Option<Self> {
        use std::os::windows::{fs::OpenOptionsExt as _, io::AsRawHandle as _};

        use winapi::um::{
            fileapi::{BY_HANDLE_FILE_INFORMATION, GetFileInformationByHandle},
            winbase::{FILE_FLAG_BACKUP_SEMANTICS, FILE_FLAG_OPEN_REPARSE_POINT},
            winnt::{FILE_SHARE_DELETE, FILE_SHARE_READ, FILE_SHARE_WRITE},
        };

        // The open asks for no access to the file's data and allows every
        // kind of sharing, so it works while another process holds the file
        // and keeps none from using it. The flags open a folder too, and a
        // link in place of what it points to.
        let file = std::fs::OpenOptions::new()
            .access_mode(0)
            .share_mode(FILE_SHARE_READ | FILE_SHARE_WRITE | FILE_SHARE_DELETE)
            .custom_flags(FILE_FLAG_BACKUP_SEMANTICS | FILE_FLAG_OPEN_REPARSE_POINT)
            .open(path.as_path())
            .ok()?;
        // SAFETY: `BY_HANDLE_FILE_INFORMATION` is a C struct of integers, for
        // which all zeroes is a valid value.
        let mut info: BY_HANDLE_FILE_INFORMATION = unsafe { std::mem::zeroed() };
        // SAFETY: `file` keeps the handle open for the call, and `info` is
        // valid for the write.
        let ok = unsafe { GetFileInformationByHandle(file.as_raw_handle().cast(), &raw mut info) };
        if ok == 0 {
            return None;
        }
        Some(Self {
            volume: u64::from(info.dwVolumeSerialNumber),
            file: (u64::from(info.nFileIndexHigh) << 32) | u64::from(info.nFileIndexLow),
        })
    }

    /// The id of the file, link or folder at `path`. This platform gives
    /// none.
    #[cfg(not(any(unix, windows)))]
    #[must_use]
    pub const fn of(_path: &AbsolutePath) -> Option<Self> {
        None
    }
}

/// When the file, link or folder at `path` was created, read without
/// following a link. `None` if nothing is there or the file system doesn't
/// say.
///
/// Linux reports the time through `statx` alone, and only for the file
/// systems that keep it, so the call is made directly: glibc and musl then
/// behave alike.
#[cfg(target_os = "linux")]
fn created(path: &AbsolutePath) -> Option<SystemTime> {
    use rustix::fs::{AtFlags, CWD, StatxFlags, statx};

    let stat = statx(CWD, path.as_path(), AtFlags::SYMLINK_NOFOLLOW, StatxFlags::BTIME).ok()?;
    if stat.stx_mask & StatxFlags::BTIME.bits() == 0 {
        return None;
    }
    let seconds = u64::try_from(stat.stx_btime.tv_sec).ok()?;
    Some(SystemTime::UNIX_EPOCH + Duration::new(seconds, stat.stx_btime.tv_nsec))
}

/// When the file, link or folder at `path` was created, read without
/// following a link. `None` if nothing is there or the file system doesn't
/// say.
#[cfg(not(target_os = "linux"))]
fn created(path: &AbsolutePath) -> Option<SystemTime> {
    std::fs::symlink_metadata(path.as_path()).ok()?.created().ok()
}

/// How long [`Reference::take`] waits for the file system's clock to move on.
const TICK_WAIT: Duration = Duration::from_millis(50);

/// How long [`Reference::take`] sleeps between two looks at the clock.
const TICK_STEP: Duration = Duration::from_millis(1);

/// A time in the file system's clock, taken before a task starts: a file
/// whose creation time is later was made once the task ran.
///
/// The time comes from a file made for it. The system clock would misjudge
/// the files of the first milliseconds, because file systems stamp with a
/// coarser clock.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Reference(SystemTime);

impl Reference {
    /// Take the reference in the folder `dir`, and return once the file
    /// system's clock has moved past it, so that a file made from then on
    /// has a later creation time. `None` if the file system gives no
    /// creation times, if `dir` can't be written, or if the clock doesn't
    /// move within [`TICK_WAIT`].
    pub async fn take(dir: &AbsolutePath) -> Option<Self> {
        let first = probe(dir)?;
        let deadline = Instant::now() + TICK_WAIT;
        loop {
            if probe(dir)? > first {
                return Some(Self(first));
            }
            if Instant::now() >= deadline {
                return None;
            }
            sleep(TICK_STEP).await;
        }
    }

    /// Whether the file, link or folder at `path` was created after the
    /// reference. A path whose creation time can't be read wasn't.
    #[must_use]
    pub fn precedes(self, path: &AbsolutePath) -> bool {
        created(path).is_some_and(|created| created > self.0)
    }
}

/// The creation time of a file made in `dir` now, which is removed again.
fn probe(dir: &AbsolutePath) -> Option<SystemTime> {
    let file = tempfile::Builder::new().prefix(".clock-").tempfile_in(dir.as_path()).ok()?;
    created(AbsolutePath::new(file.path())?)
}

#[expect(
    clippy::disallowed_methods,
    reason = "waits for the file system's clock to tick, which nothing signals"
)]
async fn sleep(duration: Duration) {
    tokio::time::sleep(duration).await;
}

#[cfg(test)]
mod tests {
    use vt_path::AbsolutePathBuf;

    use super::*;

    fn folder() -> (tempfile::TempDir, AbsolutePathBuf) {
        let tmp = tempfile::tempdir().unwrap();
        let root = AbsolutePathBuf::new(tmp.path().to_path_buf()).unwrap();
        (tmp, root)
    }

    /// A file made before the reference was taken isn't later than it, and a
    /// file made once it is returned is, whatever the resolution of the
    /// file system's clock. A file system without creation times gives no
    /// reference.
    #[tokio::test]
    async fn a_reference_tells_the_files_made_after_it() {
        let (_tmp, root) = folder();
        std::fs::write(root.join("before.txt"), "before").unwrap();
        let reference = Reference::take(&root).await;
        // Some Linux file systems keep no creation time. APFS and NTFS do.
        #[cfg(not(target_os = "linux"))]
        assert!(reference.is_some());
        let Some(reference) = reference else { return };
        std::fs::write(root.join("after.txt"), "after").unwrap();
        std::fs::create_dir(root.join("after")).unwrap();

        assert!(!reference.precedes(&root.join("before.txt")));
        assert!(reference.precedes(&root.join("after.txt")));
        assert!(reference.precedes(&root.join("after")));
        assert!(!reference.precedes(&root.join("missing.txt")));
        // Writing a file that is there keeps its creation time.
        std::fs::write(root.join("before.txt"), "again").unwrap();
        assert!(!reference.precedes(&root.join("before.txt")));
    }

    /// The probes leave nothing behind.
    #[tokio::test]
    async fn a_reference_leaves_no_file() {
        let (_tmp, root) = folder();
        let _ = Reference::take(&root).await;
        assert_eq!(std::fs::read_dir(&root).unwrap().count(), 0);
    }

    #[tokio::test]
    async fn a_folder_that_is_missing_gives_no_reference() {
        let (_tmp, root) = folder();
        assert_eq!(Reference::take(&root.join("missing")).await, None);
    }

    /// Two files have two ids, a file keeps its id while it is written in
    /// place, and a path with nothing at it has none.
    #[test]
    fn an_id_names_one_file() {
        let (_tmp, root) = folder();
        std::fs::write(root.join("a.txt"), "a").unwrap();
        std::fs::write(root.join("b.txt"), "b").unwrap();
        let a = FileId::of(&root.join("a.txt"));
        if cfg!(any(unix, windows)) {
            assert!(a.is_some());
        }
        assert_ne!(a, FileId::of(&root.join("b.txt")));
        std::fs::write(root.join("a.txt"), "a, again").unwrap();
        assert_eq!(FileId::of(&root.join("a.txt")), a);
        assert_eq!(FileId::of(&root.join("missing.txt")), None);
        // A file renamed over another keeps its own id.
        std::fs::rename(root.join("b.txt"), root.join("a.txt")).unwrap();
        assert_ne!(FileId::of(&root.join("a.txt")), a);
    }
}
