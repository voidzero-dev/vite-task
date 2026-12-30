//! Versions from inode numbers, sizes and times.

use std::{
    fs::{File, Metadata},
    os::unix::fs::MetadataExt as _,
};

use vt_path::AbsolutePath;
use wincode::{SchemaRead, SchemaWrite};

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
#[derive(Debug, Clone, Copy, PartialEq, Eq, SchemaWrite, SchemaRead)]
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

impl Version {
    pub(super) fn is_older_than(&self, later: &Self) -> bool {
        self.device == later.device && self.changed < later.changed
    }
}

pub(super) fn of_file(file: &File) -> Option<Version> {
    from_metadata(&file.metadata().ok()?)
}

pub(super) fn of_path(path: &AbsolutePath) -> Option<Version> {
    from_metadata(&std::fs::metadata(path.as_path()).ok()?)
}

#[cfg(not(target_os = "macos"))]
pub(super) fn with_metadata(path: &AbsolutePath) -> std::io::Result<(Metadata, Option<Version>)> {
    let metadata = std::fs::symlink_metadata(path.as_path())?;
    let version = if metadata.is_file() { from_metadata(&metadata) } else { None };
    Ok((metadata, version))
}

/// On these file systems, the first write through a memory map updates the
/// times, and [`may_have_writer`] finds every program that has one already.
/// Not on `overlayfs`, which hides a map whose file was closed, nor on `tmpfs`,
/// where a map that was read from before can be written to without a trace. On a
/// network drive, this computer may still have the metadata from before another
/// one changed the file.
#[cfg(target_os = "linux")]
pub(super) fn can_be_kept(path: &AbsolutePath) -> bool {
    use nix::sys::statfs::{BTRFS_SUPER_MAGIC, EXT4_SUPER_MAGIC, XFS_SUPER_MAGIC, statfs};

    statfs(path.as_path()).is_ok_and(|info| {
        [BTRFS_SUPER_MAGIC, EXT4_SUPER_MAGIC, XFS_SUPER_MAGIC].contains(&info.filesystem_type())
    })
}

/// Linux grants a read lease only while no program has the file open for
/// writing, which includes memory maps, and only to the owner of the file.
#[cfg(target_os = "linux")]
pub(super) fn may_have_writer(file: &File) -> bool {
    use std::os::fd::AsRawFd as _;

    use nix::libc::{F_RDLCK, F_SETLEASE, F_UNLCK, SIGURG, c_int, fcntl};

    /// From `fcntl.h`. `libc` doesn't declare it for every target.
    const F_SETSIG: c_int = 10;

    let fd = file.as_raw_fd();
    // A program that opens the file for writing right now waits until the
    // lease is given up below. Linux then also sends a signal, by default one
    // that ends this process, so choose one that is ignored.
    // SAFETY: the descriptor is open, and none of these takes a pointer.
    unsafe {
        fcntl(fd, F_SETSIG, SIGURG) != 0
            || fcntl(fd, F_SETLEASE, F_RDLCK) != 0
            || fcntl(fd, F_SETLEASE, F_UNLCK) != 0
    }
}

#[cfg(not(any(target_os = "linux", target_os = "macos")))]
pub(super) const fn can_be_kept(_path: &AbsolutePath) -> bool {
    false
}

#[cfg(not(any(target_os = "linux", target_os = "macos")))]
pub(super) const fn may_have_writer(_file: &File) -> bool {
    true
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
