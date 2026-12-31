//! Versions from inode numbers, sizes and times.

use std::{
    fs::{File, Metadata},
    os::unix::fs::MetadataExt as _,
};

use nix::time::{ClockId, clock_gettime};
use vt_path::AbsolutePath;

/// Since Linux 6.13, ext4, XFS, Btrfs and tmpfs have multigrain timestamps: the
/// first change after the times were looked up always gives new ones. That
/// covers a read only if the lookup comes before it.
///
/// Some changes that keep the size can still go unnoticed:
///
/// - On older kernels and other file systems, the second of two writes within
///   one tick of the clock, if the file is read between them.
/// - A write that the read overlaps, because Linux updates the times before the
///   content.
/// - A write through a memory map to a page that was already written to and
///   isn't on disk yet.
///
/// On a network drive, any change from another computer can go unnoticed while
/// this one still has the metadata cached.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) struct Version {
    device: u64,
    /// Tells a file from one moved over it.
    inode: u64,
    size: u64,
    /// When the content was last written, in seconds and nanoseconds. Programs
    /// can set it, as `tar` does.
    modified: (i64, i64),
    /// When the content or the metadata last changed.
    changed: (i64, i64),
}

/// In nanoseconds, as [`change_time`] is.
pub(super) const TEN_MILLISECONDS: i64 = 10_000_000;

/// The clock that file systems take times from, in nanoseconds since the Unix
/// epoch.
pub(super) fn clock() -> Option<i64> {
    #[cfg(not(target_os = "macos"))]
    const CLOCK: ClockId = ClockId::CLOCK_REALTIME_COARSE;
    #[cfg(target_os = "macos")]
    const CLOCK: ClockId = ClockId::CLOCK_REALTIME;

    let now = clock_gettime(CLOCK).ok()?;
    nanoseconds((now.tv_sec(), now.tv_nsec()))
}

pub(super) fn change_time(version: Version) -> Option<i64> {
    nanoseconds(version.changed)
}

/// A time in seconds and nanoseconds, in nanoseconds.
pub(super) fn nanoseconds((seconds, nanoseconds): (i64, i64)) -> Option<i64> {
    seconds.checked_mul(1_000_000_000)?.checked_add(nanoseconds)
}

pub(super) fn of_file(file: &File) -> Option<Version> {
    from_metadata(&file.metadata().ok()?)
}

pub(super) fn of_path(path: &AbsolutePath) -> Option<Version> {
    from_metadata(&std::fs::metadata(path.as_path()).ok()?)
}

fn from_metadata(metadata: &Metadata) -> Option<Version> {
    // The metadata of a device or a pipe says nothing about what it reads as.
    let is_covered = metadata.is_file() || metadata.is_dir();
    // The file system doesn't record change times.
    if !is_covered || metadata.ctime() == 0 {
        return None;
    }
    Some(Version {
        device: metadata.dev(),
        inode: metadata.ino(),
        size: metadata.size(),
        modified: (metadata.mtime(), metadata.mtime_nsec()),
        changed: (metadata.ctime(), metadata.ctime_nsec()),
    })
}
