use core::{fmt, marker::PhantomData};

use crate::{Error, Result};

#[cfg(test)]
mod tests;

/// A raw Unix file descriptor.
pub type RawFd = i32;

/// A borrowed file descriptor, or a special value such as [`CWD`] that system
/// calls accept in place of one.
///
/// Implements [`fmt::Write`], which writes the text with [`io::write`].
///
/// [`io::write`]: crate::io::write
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
    /// Borrows a raw descriptor.
    ///
    /// # Safety
    ///
    /// `fd` must stay open for the returned lifetime, or be a special value
    /// that every call it is passed to accepts.
    ///
    /// # Panics
    ///
    /// Panics if `fd` is `-1`.
    #[must_use]
    pub const unsafe fn borrow_raw(fd: RawFd) -> Self {
        assert!(fd != -1, "-1 is not a borrowed file descriptor");
        Self { fd, lifetime: PhantomData }
    }

    /// Borrows a raw descriptor, or returns `None` if it is `-1`.
    ///
    /// Use this for a descriptor that comes from other code, which may be the
    /// `-1` of a failed `open`.
    ///
    /// # Safety
    ///
    /// Unless `fd` is `-1`, it must meet the requirements of
    /// [`borrow_raw`](Self::borrow_raw).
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

    /// Returns the raw descriptor.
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

/// Writes text without buffering. Interrupted and partial writes are continued.
///
/// Any other error becomes [`fmt::Error`], and part of the text may have been
/// written by then. Output can mix with that of other writers. As with any
/// `write` call, this can block, or raise `SIGPIPE` on a broken pipe.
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
    /// Takes ownership of a raw descriptor.
    ///
    /// # Safety
    ///
    /// `fd` must be open, and nothing else may own or close it.
    #[must_use]
    pub const unsafe fn from_raw_fd(fd: RawFd) -> Self {
        debug_assert!(fd >= 0);
        Self { fd }
    }

    /// Borrows the descriptor.
    #[must_use]
    pub const fn as_fd(&self) -> BorrowedFd<'_> {
        // SAFETY: `self` keeps the descriptor open for the returned lifetime.
        unsafe { BorrowedFd::borrow_raw(self.fd) }
    }

    /// Returns the raw descriptor, which `self` still closes on drop.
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

/// The current directory (`AT_FDCWD`), for functions that resolve a path
/// relative to a directory descriptor.
// SAFETY: `AT_FDCWD` is a permanent reserved value accepted by `*at` calls.
pub const CWD: BorrowedFd<'static> = unsafe { BorrowedFd::borrow_raw(CWD_RAW) };
