use core::mem::MaybeUninit;

use bitflags::bitflags;

#[cfg(any(target_os = "linux", target_os = "none"))]
use super::linux as imp;
#[cfg(any(target_os = "linux", target_os = "none"))]
pub use super::linux::{clear_close_on_exec, readlinkat};
#[cfg(target_os = "macos")]
use super::mac as imp;
#[cfg(target_os = "macos")]
pub use super::mac::{fcntl_getpath, fgetattrlist_user_access, stat};
use crate::{BorrowedFd, CStr, Fat, OwnedFd, Result};

type ModeBits = imp::ModeBits;

bitflags! {
    /// How [`openat`] opens a file.
    #[derive(Clone, Copy, Debug, Eq, PartialEq)]
    pub struct OFlags: u32 {
        /// Open for reading. This is 0, so it is the default.
        const RDONLY = imp::O_RDONLY;
        /// Open for reading and writing.
        const RDWR = imp::O_RDWR;
        /// Create the file if it does not exist.
        const CREATE = imp::O_CREAT;
        /// With `CREATE`, fail if the file already exists.
        const EXCL = imp::O_EXCL;
        /// Close the descriptor when the process calls `exec`.
        const CLOEXEC = imp::O_CLOEXEC;
        /// Don't wait. Without it, opening a FIFO waits for the other end to
        /// be opened.
        const NONBLOCK = imp::O_NONBLOCK;
        /// If the path is a symbolic link, fail with `ELOOP` instead of
        /// following it. With `PATH` on Linux, open the link itself.
        const NOFOLLOW = imp::O_NOFOLLOW;
        /// Get a descriptor that refers to the file, but can't read or write
        /// it. Available on Linux.
        #[cfg(any(target_os = "linux", target_os = "none"))]
        const PATH = imp::O_PATH;
        /// Open a directory to start relative paths at. It needs permission to
        /// search the directory, as `chdir` does, but not to read it. Available
        /// on macOS.
        #[cfg(target_os = "macos")]
        const SEARCH = imp::O_SEARCH;
    }

    /// Permissions of a file that [`openat`] creates, less those in the
    /// process's umask.
    #[derive(Clone, Copy, Debug, Eq, PartialEq)]
    pub struct Mode: ModeBits {
        /// The owner may read.
        const RUSR = imp::S_IRUSR;
        /// The owner may write.
        const WUSR = imp::S_IWUSR;
    }

    /// Options for [`unlinkat`].
    #[derive(Clone, Copy, Debug, Eq, PartialEq)]
    pub struct AtFlags: u32 {
        /// Remove an empty directory. Without it, only other kinds of file can
        /// be removed.
        const REMOVEDIR = imp::AT_REMOVEDIR;
    }

    /// Permissions to check with [`faccessat`]. The empty set checks that the
    /// file exists.
    #[derive(Clone, Copy, Debug, Eq, PartialEq)]
    pub struct AccessFlags: u32 {
        /// Permission to execute the file, or to search the directory.
        const X_OK = imp::X_OK;
    }
}

/// What [`fstat`] returns about a file.
#[derive(Clone, Copy, Debug)]
pub struct Stat {
    /// The size in bytes.
    pub st_size: i64,
    /// Whether this is a regular file, so not a directory, device, FIFO or
    /// socket.
    pub is_file: bool,
    /// Whether this is a directory.
    pub is_dir: bool,
    /// When the content, the entries or the metadata last changed
    /// (`st_ctim`), in nanoseconds since the Unix epoch.
    pub changed: i64,
}

impl Stat {
    /// `seconds` and `nanoseconds` are the raw `st_ctim`, whose types differ
    /// between platforms. A time out of range, in 2262, becomes 0.
    pub(super) fn changed_from(seconds: impl Into<i128>, nanoseconds: impl Into<i128>) -> i64 {
        i64::try_from(seconds.into() * 1_000_000_000 + nanoseconds.into()).unwrap_or(0)
    }
}

/// The platform's `PATH_MAX`: the longest path that system calls take, including
/// the terminating NUL. It is 4096 on Linux and 1024 on macOS.
pub const PATH_MAX: usize = imp::PATH_MAX;

/// Checks that the process has the permissions in `mode` for the file at `path`,
/// using its real user and group IDs.
///
/// A relative `path` starts at `dirfd`, or at the current directory if that is
/// [`CWD`](crate::CWD).
///
/// # Errors
///
/// Returns the error from `faccessat(2)`, which is
/// [`Error::ACCES`](crate::Error::ACCES) if a permission is missing.
pub fn faccessat<R>(dirfd: BorrowedFd<'_>, path: CStr<'_, R>, mode: AccessFlags) -> Result<()> {
    imp::faccessat(dirfd, path, mode)
}

/// Opens the file at `path`.
///
/// A relative `path` starts at `dirfd`, or at the current directory if that is
/// [`CWD`](crate::CWD). `mode` only matters if this creates a file.
///
/// # Errors
///
/// Returns the error from `openat(2)`.
pub fn openat<R>(
    dirfd: BorrowedFd<'_>,
    path: CStr<'_, R>,
    flags: OFlags,
    mode: Mode,
) -> Result<OwnedFd> {
    imp::openat(dirfd, path, flags, mode)
}

/// Removes the file at `path`. If it is a symbolic link, removes the link.
///
/// A relative `path` starts at `dirfd`, or at the current directory if that is
/// [`CWD`](crate::CWD).
///
/// # Errors
///
/// Returns the error from `unlinkat(2)`.
pub fn unlinkat<R>(dirfd: BorrowedFd<'_>, path: CStr<'_, R>, flags: AtFlags) -> Result<()> {
    imp::unlinkat(dirfd, path, flags)
}

/// Returns the size, kind and last change of an open file.
///
/// # Errors
///
/// Returns the error from `fstat(2)`.
pub fn fstat(fd: BorrowedFd<'_>) -> Result<Stat> {
    imp::fstat(fd)
}

/// Sets the length of a file that is open for writing. If the file grows, the
/// new part reads as zeros.
///
/// # Errors
///
/// Returns the error from `ftruncate(2)`. If `len` is larger than `i64::MAX`,
/// that is [`Error::INVAL`](crate::Error::INVAL) on Linux and
/// [`Error::OVERFLOW`](crate::Error::OVERFLOW) on macOS.
pub fn ftruncate(fd: BorrowedFd<'_>, len: u64) -> Result<()> {
    imp::ftruncate(fd, len)
}

/// Writes the path of the current directory to the start of `buf` and returns
/// it.
///
/// On Linux, the path starts with `(unreachable)` if the directory is outside
/// the process's root directory. On macOS, it can be out of date, for example if
/// the directory was removed.
///
/// # Errors
///
/// Returns [`Error::RANGE`](crate::Error::RANGE) if `buf` is too small.
/// [`PATH_MAX`] bytes are enough for most directories, but the path can be longer
/// than that, and then this fails with any buffer.
///
/// On macOS, this opens the directory, so it fails if the process isn't allowed
/// to read it.
pub fn getcwd(buf: &mut [MaybeUninit<u8>]) -> Result<CStr<'_, Fat>> {
    imp::getcwd(buf)
}
