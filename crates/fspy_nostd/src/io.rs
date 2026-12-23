//! Reading and writing file descriptors, on Linux and macOS.
//!
//! Each function makes one system call. It can transfer fewer bytes than asked
//! for, and fails with [`Error::INTR`] if a signal interrupts it.

use crate::{BorrowedFd, Error, Result};

/// Reads into `buf` and returns the number of bytes read, which is 0 at the end
/// of the file.
///
/// # Errors
///
/// Returns the error from `read(2)`.
pub fn read(fd: BorrowedFd<'_>, buf: &mut [u8]) -> Result<usize> {
    #[cfg(any(target_os = "linux", target_os = "none"))]
    {
        // SAFETY: `fd` stays borrowed and `buf` is writable for its whole length.
        unsafe {
            syscalls::syscall!(syscalls::Sysno::read, fd.as_raw_fd(), buf.as_mut_ptr(), buf.len())
        }
        .map_err(Error::from)
    }
    #[cfg(target_os = "macos")]
    {
        // SAFETY: `fd` stays borrowed and `buf` is writable for its whole length.
        let read = unsafe { libc::read(fd.as_raw_fd(), buf.as_mut_ptr().cast(), buf.len()) };
        if read == -1 { Err(Error::last_os_error()) } else { Ok(read.cast_unsigned()) }
    }
}

/// Reads into `buf` from `offset` in the file and returns the number of bytes
/// read, which is 0 at the end of the file. The descriptor's own offset is
/// neither used nor changed.
///
/// # Errors
///
/// Returns the error from `pread(2)`, or [`Error::INVAL`] if `offset` is larger
/// than `i64::MAX`.
pub fn pread(fd: BorrowedFd<'_>, buf: &mut [u8], offset: u64) -> Result<usize> {
    #[cfg(any(target_os = "linux", target_os = "none"))]
    {
        // SAFETY: `fd` stays borrowed and `buf` is writable for its whole length.
        unsafe {
            syscalls::syscall!(
                syscalls::Sysno::pread64,
                fd.as_raw_fd(),
                buf.as_mut_ptr(),
                buf.len(),
                offset
            )
        }
        .map_err(Error::from)
    }
    #[cfg(target_os = "macos")]
    {
        let offset = libc::off_t::try_from(offset).map_err(|_| Error::INVAL)?;
        // SAFETY: `fd` stays borrowed and `buf` is writable for its whole length.
        let read =
            unsafe { libc::pread(fd.as_raw_fd(), buf.as_mut_ptr().cast(), buf.len(), offset) };
        if read == -1 { Err(Error::last_os_error()) } else { Ok(read.cast_unsigned()) }
    }
}

/// Writes `buf` and returns the number of bytes written, which can be less than
/// its length.
///
/// # Errors
///
/// Returns the error from `write(2)`.
pub fn write(fd: BorrowedFd<'_>, buf: &[u8]) -> Result<usize> {
    #[cfg(any(target_os = "linux", target_os = "none"))]
    {
        // SAFETY: `fd` stays borrowed and `buf` is readable for its full length.
        unsafe {
            syscalls::syscall!(syscalls::Sysno::write, fd.as_raw_fd(), buf.as_ptr(), buf.len())
        }
        .map_err(Error::from)
    }
    #[cfg(target_os = "macos")]
    {
        // SAFETY: `fd` stays borrowed and `buf` is readable for its full length.
        let written = unsafe { libc::write(fd.as_raw_fd(), buf.as_ptr().cast(), buf.len()) };
        if written == -1 { Err(Error::last_os_error()) } else { Ok(written.cast_unsigned()) }
    }
}
