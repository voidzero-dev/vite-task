use core::{mem::MaybeUninit, slice};

use crate::{
    BorrowedFd, CStr, Error, Fat, OwnedFd, Result, Thin,
    fs::{AccessFlags, AtFlags, Mode, OFlags, Stat},
};

// Linux UAPI `PATH_MAX`.
pub(super) const PATH_MAX: usize = 4096;
pub(super) const O_RDONLY: u32 = linux_raw_sys::general::O_RDONLY;
pub(super) const O_RDWR: u32 = linux_raw_sys::general::O_RDWR;
pub(super) const O_CREAT: u32 = linux_raw_sys::general::O_CREAT;
pub(super) const O_EXCL: u32 = linux_raw_sys::general::O_EXCL;
pub(super) const O_CLOEXEC: u32 = linux_raw_sys::general::O_CLOEXEC;
pub(super) const O_NONBLOCK: u32 = linux_raw_sys::general::O_NONBLOCK;
pub(super) const O_NOFOLLOW: u32 = linux_raw_sys::general::O_NOFOLLOW;
pub(super) const O_PATH: u32 = linux_raw_sys::general::O_PATH;
pub(super) const AT_REMOVEDIR: u32 = linux_raw_sys::general::AT_REMOVEDIR;
pub(super) const X_OK: u32 = linux_raw_sys::general::X_OK;
pub(super) type ModeBits = u32;
pub(super) const S_IRUSR: ModeBits = linux_raw_sys::general::S_IRUSR;
pub(super) const S_IWUSR: ModeBits = linux_raw_sys::general::S_IWUSR;

#[expect(clippy::needless_pass_by_value, reason = "CStr is a borrowed value type")]
pub(super) fn faccessat<R>(
    dirfd: BorrowedFd<'_>,
    path: CStr<'_, R>,
    mode: AccessFlags,
) -> Result<()> {
    // SAFETY: `dirfd` remains borrowed and `path` is NUL-terminated for the
    // syscall.
    unsafe {
        syscalls::syscall!(
            syscalls::Sysno::faccessat,
            dirfd.as_raw_fd(),
            path.as_ptr(),
            mode.bits()
        )
    }
    .map_err(Error::from)?;
    Ok(())
}

#[expect(clippy::needless_pass_by_value, reason = "CStr is a borrowed value type")]
pub(super) fn openat<R>(
    dirfd: BorrowedFd<'_>,
    path: CStr<'_, R>,
    flags: OFlags,
    mode: Mode,
) -> Result<OwnedFd> {
    // SAFETY: `dirfd` remains borrowed and `path` is NUL-terminated. The
    // kernel receives all four syscall arguments explicitly.
    let fd = unsafe {
        syscalls::syscall!(
            syscalls::Sysno::openat,
            dirfd.as_raw_fd(),
            path.as_ptr(),
            flags.bits(),
            mode.bits()
        )
    }
    .map_err(Error::from)?;

    // This should not fail with a well-behaved kernel: `openat` returns a
    // nonnegative `c_int` file descriptor.
    let fd = i32::try_from(fd).map_err(|_| Error::OVERFLOW)?;

    // SAFETY: a successful `openat` returns a new owned descriptor.
    Ok(unsafe { OwnedFd::from_raw_fd(fd) })
}

#[expect(clippy::needless_pass_by_value, reason = "CStr is a borrowed value type")]
pub(super) fn unlinkat<R>(dirfd: BorrowedFd<'_>, path: CStr<'_, R>, flags: AtFlags) -> Result<()> {
    // SAFETY: `dirfd` remains borrowed and `path` is NUL-terminated for the
    // syscall.
    unsafe {
        syscalls::syscall!(
            syscalls::Sysno::unlinkat,
            dirfd.as_raw_fd(),
            path.as_ptr(),
            flags.bits()
        )
    }
    .map_err(Error::from)?;
    Ok(())
}

pub(super) fn fstat(fd: BorrowedFd<'_>) -> Result<Stat> {
    let mut raw = core::mem::MaybeUninit::<linux_raw_sys::general::stat>::zeroed();
    // SAFETY: `fd` remains borrowed and `raw` points to writable storage for
    // the kernel's architecture-specific `stat` structure.
    unsafe { syscalls::syscall!(syscalls::Sysno::fstat, fd.as_raw_fd(), raw.as_mut_ptr()) }
        .map_err(Error::from)?;
    // SAFETY: a successful `fstat` initialized the complete structure.
    let raw = unsafe { raw.assume_init() };
    let file_type = raw.st_mode & linux_raw_sys::general::S_IFMT;
    Ok(Stat {
        st_size: raw.st_size,
        is_file: file_type == linux_raw_sys::general::S_IFREG,
        is_dir: file_type == linux_raw_sys::general::S_IFDIR,
        changed: Stat::changed_from(raw.st_ctime, raw.st_ctime_nsec),
    })
}

pub(super) fn ftruncate(fd: BorrowedFd<'_>, len: u64) -> Result<()> {
    // SAFETY: `fd` remains borrowed; the kernel receives the desired length
    // by value and validates whether it is representable for the file.
    unsafe { syscalls::syscall!(syscalls::Sysno::ftruncate, fd.as_raw_fd(), len) }
        .map_err(Error::from)?;
    Ok(())
}

/// Keeps `fd` open when the process calls `exec`, by clearing its close-on-exec
/// flag.
///
/// Available on Linux.
///
/// # Errors
///
/// Returns the error from `fcntl(2)`.
pub fn clear_close_on_exec(fd: BorrowedFd<'_>) -> Result<()> {
    // SAFETY: `fd` remains borrowed, and `F_SETFD` takes the new descriptor
    // flags by value.
    unsafe {
        syscalls::syscall!(
            syscalls::Sysno::fcntl,
            fd.as_raw_fd(),
            linux_raw_sys::general::F_SETFD,
            0
        )
    }
    .map_err(Error::from)?;
    Ok(())
}

/// Writes the target of the symbolic link at `path` to the start of `buf` and
/// returns it, without a terminating NUL.
///
/// A target that is too long for `buf` is cut off without an error. If the
/// result is as long as `buf`, try again with a larger one.
///
/// A relative `path` starts at `dirfd`, or at the current directory if that is
/// [`CWD`](crate::CWD).
///
/// Available on Linux.
///
/// # Errors
///
/// Returns the error from `readlinkat(2)`.
pub fn readlinkat<'buf>(
    dirfd: BorrowedFd<'_>,
    path: CStr<'_, Thin>,
    buf: &'buf mut [MaybeUninit<u8>],
) -> Result<&'buf [u8]> {
    // SAFETY: `dirfd` remains borrowed, `path` is NUL-terminated, and `buf`
    // is writable for `buf.len()` bytes. `readlinkat` returns the initialized
    // byte count.
    let initialized = unsafe {
        syscalls::syscall!(
            syscalls::Sysno::readlinkat,
            dirfd.as_raw_fd(),
            path.as_ptr(),
            buf.as_mut_ptr(),
            buf.len()
        )
    }
    .map_err(Error::from)?;

    // SAFETY: the syscall initialized exactly this prefix.
    Ok(unsafe { slice::from_raw_parts(buf.as_ptr().cast(), initialized) })
}

pub(super) fn getcwd(buf: &mut [MaybeUninit<u8>]) -> Result<CStr<'_, Fat>> {
    // SAFETY: `buf` is writable for exactly `buf.len()` bytes. The syscall
    // writes no more than that and returns the initialized length including
    // its terminating NUL.
    let initialized =
        unsafe { syscalls::syscall!(syscalls::Sysno::getcwd, buf.as_mut_ptr(), buf.len()) }
            .map_err(Error::from)?;

    // SAFETY: the syscall initialized this prefix through its terminating NUL.
    let bytes = unsafe { slice::from_raw_parts(buf.as_ptr().cast(), initialized) };
    // SAFETY: the syscall returned one NUL-terminated pathname.
    Ok(unsafe { CStr::from_units_with_nul_unchecked(bytes) })
}
