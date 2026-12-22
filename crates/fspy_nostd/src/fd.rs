use core::{fmt, marker::PhantomData};

use crate::{Error, Result};

#[cfg(test)]
mod tests;

/// A raw Unix file descriptor.
pub type RawFd = i32;

/// A borrowed file descriptor or a reserved descriptor value accepted by the
/// receiving system call, such as [`CWD`].
#[derive(Clone, Copy)]
#[repr(transparent)]
pub struct BorrowedFd<'fd> {
    fd: RawFd,
    lifetime: PhantomData<&'fd OwnedFd>,
}

/// An owned file descriptor, closed on drop.
#[repr(transparent)]
pub struct OwnedFd {
    fd: RawFd,
}

impl BorrowedFd<'_> {
    /// Borrows a raw descriptor or reserved descriptor value.
    ///
    /// # Safety
    ///
    /// A real descriptor must remain open for the returned lifetime. A
    /// reserved value must be valid for every operation receiving the borrow.
    /// The value `-1` is never permitted.
    ///
    /// # Panics
    ///
    /// Panics when `fd` is `-1`.
    #[must_use]
    pub const unsafe fn borrow_raw(fd: RawFd) -> Self {
        assert!(fd != -1, "-1 is not a borrowed file descriptor");
        Self { fd, lifetime: PhantomData }
    }

    /// Borrows a descriptor argument passed by a caller, or returns `None`
    /// when it is `-1`.
    ///
    /// Callers can pass `-1` unchecked from a failed call such as `open`.
    /// The kernel rejects it with `EBADF` wherever it uses the descriptor,
    /// so it is not a caller error to report here.
    ///
    /// # Safety
    ///
    /// Any value other than `-1` must satisfy [`Self::borrow_raw`].
    #[must_use]
    pub const unsafe fn try_borrow_raw(fd: RawFd) -> Option<Self> {
        if fd == -1 {
            None
        } else {
            // SAFETY: `fd` is not `-1`, and the caller upholds the
            // remaining requirements of `borrow_raw`.
            Some(unsafe { Self::borrow_raw(fd) })
        }
    }

    /// Returns the raw descriptor without transferring ownership.
    #[must_use]
    pub const fn as_raw_fd(self) -> RawFd {
        self.fd
    }
}

impl fmt::Debug for BorrowedFd<'_> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_tuple("BorrowedFd").field(&self.fd).finish()
    }
}

/// Writes UTF-8 directly, retrying interrupted and partial writes.
///
/// Zero progress and other write errors return [`fmt::Error`]. Output may
/// already have been written when an error is returned. Writes may block,
/// interleave with other writers, or raise `SIGPIPE` on a broken pipe.
/// This implementation adds no locks or allocation; formatting arguments
/// may have their own runtime requirements.
impl fmt::Write for BorrowedFd<'_> {
    fn write_str(&mut self, text: &str) -> fmt::Result {
        write_all(text.as_bytes(), |bytes| crate::io::write(*self, bytes))
    }
}

fn write_all(mut bytes: &[u8], mut write: impl FnMut(&[u8]) -> Result<usize>) -> fmt::Result {
    while !bytes.is_empty() {
        match write(bytes) {
            Ok(0) => return Err(fmt::Error),
            Ok(count) => bytes = bytes.get(count..).ok_or(fmt::Error)?,
            Err(error) if error == Error::INTR => {}
            Err(_) => return Err(fmt::Error),
        }
    }
    Ok(())
}

impl OwnedFd {
    /// Takes ownership of a raw descriptor, such as one returned by the
    /// operating system or inherited across `execve`.
    ///
    /// # Safety
    ///
    /// `fd` must be a valid, uniquely owned descriptor that may be closed.
    #[must_use]
    pub const unsafe fn from_raw_fd(fd: RawFd) -> Self {
        debug_assert!(fd >= 0);
        Self { fd }
    }

    /// Borrows this descriptor.
    #[must_use]
    pub const fn as_fd(&self) -> BorrowedFd<'_> {
        // SAFETY: `self` keeps the descriptor open for the returned lifetime.
        unsafe { BorrowedFd::borrow_raw(self.fd) }
    }

    /// Returns the raw descriptor without transferring ownership.
    #[must_use]
    pub const fn as_raw_fd(&self) -> RawFd {
        self.fd
    }
}

impl Drop for OwnedFd {
    fn drop(&mut self) {
        #[cfg(any(target_os = "linux", target_os = "none"))]
        {
            // SAFETY: this type owns the descriptor and closes it exactly
            // once. Close errors cannot be acted on during drop.
            let _ = unsafe { syscalls::syscall!(syscalls::Sysno::close, self.fd) };
        }
        #[cfg(target_os = "macos")]
        {
            // SAFETY: this type owns the descriptor and closes it exactly
            // once. Close errors cannot be acted on during drop.
            let _ = unsafe { libc::close(self.fd) };
        }
    }
}

#[cfg(any(target_os = "linux", target_os = "none"))]
const CWD_RAW: RawFd = linux_raw_sys::general::AT_FDCWD;
#[cfg(target_os = "macos")]
const CWD_RAW: RawFd = libc::AT_FDCWD;

/// The reserved directory descriptor representing the current directory.
// SAFETY: `AT_FDCWD` is a permanent reserved value accepted by `*at` calls.
pub const CWD: BorrowedFd<'static> = unsafe { BorrowedFd::borrow_raw(CWD_RAW) };
