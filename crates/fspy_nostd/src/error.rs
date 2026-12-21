#[cfg(target_os = "macos")]
use libc::__error;
#[cfg(windows)]
use windows_sys::Win32::Foundation::{
    ERROR_FILE_NOT_FOUND, ERROR_INSUFFICIENT_BUFFER, ERROR_INVALID_DATA, ERROR_NOT_ENOUGH_MEMORY,
    GetLastError,
};

/// An operating-system error code.
#[cfg(any(target_os = "linux", target_os = "none", target_os = "macos"))]
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
#[repr(transparent)]
pub struct Error(i32);

/// An operating-system error code.
#[cfg(windows)]
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
#[repr(transparent)]
pub struct Error(u32);

#[cfg(any(target_os = "linux", target_os = "none", target_os = "macos"))]
impl Error {
    pub const ACCES: Self = Self(errno::ACCES);
    pub const BADF: Self = Self(errno::BADF);
    pub const INTR: Self = Self(errno::INTR);
    pub const INVAL: Self = Self(errno::INVAL);
    pub const LOOP: Self = Self(errno::LOOP);
    pub const NAMETOOLONG: Self = Self(errno::NAMETOOLONG);
    pub const NOENT: Self = Self(errno::NOENT);
    pub const NOEXEC: Self = Self(errno::NOEXEC);
    pub const NOMEM: Self = Self(errno::NOMEM);
    pub const NOTDIR: Self = Self(errno::NOTDIR);
    pub const OVERFLOW: Self = Self(errno::OVERFLOW);
    pub const RANGE: Self = Self(errno::RANGE);
    pub const TOOBIG: Self = Self(errno::TOOBIG);
    pub const TXTBSY: Self = Self(errno::TXTBSY);

    /// Creates an error from a raw errno value.
    #[must_use]
    pub const fn from_raw_os_error(code: i32) -> Self {
        Self(code)
    }

    /// Returns the raw errno value.
    #[must_use]
    pub const fn raw_os_error(self) -> i32 {
        self.0
    }

    /// Returns the calling thread's last operating-system error.
    ///
    /// Call this immediately after the failing libc call: anything in between,
    /// including drops, can overwrite the thread-local error code.
    #[cfg(target_os = "macos")]
    #[must_use]
    pub fn last_os_error() -> Self {
        // SAFETY: libSystem exposes the calling thread's errno through this
        // non-null pointer.
        Self::from_raw_os_error(unsafe { __error().read() })
    }
}

#[cfg(windows)]
impl Error {
    /// The buffer supplied to the call was too small.
    pub const INSUFFICIENT_BUFFER: Self = Self(ERROR_INSUFFICIENT_BUFFER);
    /// The returned data did not satisfy the expected format.
    pub const INVALID_DATA: Self = Self(ERROR_INVALID_DATA);
    /// The requested file does not exist.
    pub const NOENT: Self = Self(ERROR_FILE_NOT_FOUND);
    /// Storage could not be allocated.
    pub const NOMEM: Self = Self(ERROR_NOT_ENOUGH_MEMORY);

    /// Creates an error from a raw Windows error code.
    #[must_use]
    pub const fn from_raw_os_error(code: u32) -> Self {
        Self(code)
    }

    /// Returns the raw Windows error code.
    #[must_use]
    pub const fn raw_os_error(self) -> u32 {
        self.0
    }

    /// Returns the calling thread's last operating-system error.
    ///
    /// Call this immediately after the failing Win32 call: anything in
    /// between, including drops, can overwrite the thread-local error code.
    #[must_use]
    pub fn last_os_error() -> Self {
        // SAFETY: `GetLastError` reads thread-local error state.
        Self::from_raw_os_error(unsafe { GetLastError() })
    }
}

#[cfg(any(target_os = "linux", target_os = "none"))]
impl From<syscalls::Errno> for Error {
    fn from(error: syscalls::Errno) -> Self {
        Self::from_raw_os_error(error.into_raw())
    }
}

#[cfg(any(target_os = "linux", target_os = "none"))]
mod errno {
    pub const ACCES: i32 = linux_raw_sys::errno::EACCES.cast_signed();
    pub const BADF: i32 = linux_raw_sys::errno::EBADF.cast_signed();
    pub const INTR: i32 = linux_raw_sys::errno::EINTR.cast_signed();
    pub const INVAL: i32 = linux_raw_sys::errno::EINVAL.cast_signed();
    pub const LOOP: i32 = linux_raw_sys::errno::ELOOP.cast_signed();
    pub const NAMETOOLONG: i32 = linux_raw_sys::errno::ENAMETOOLONG.cast_signed();
    pub const NOMEM: i32 = linux_raw_sys::errno::ENOMEM.cast_signed();
    pub const NOENT: i32 = linux_raw_sys::errno::ENOENT.cast_signed();
    pub const NOEXEC: i32 = linux_raw_sys::errno::ENOEXEC.cast_signed();
    pub const NOTDIR: i32 = linux_raw_sys::errno::ENOTDIR.cast_signed();
    pub const OVERFLOW: i32 = linux_raw_sys::errno::EOVERFLOW.cast_signed();
    pub const RANGE: i32 = linux_raw_sys::errno::ERANGE.cast_signed();
    pub const TOOBIG: i32 = linux_raw_sys::errno::E2BIG.cast_signed();
    pub const TXTBSY: i32 = linux_raw_sys::errno::ETXTBSY.cast_signed();
}

#[cfg(target_os = "macos")]
mod errno {
    pub const ACCES: i32 = libc::EACCES;
    pub const BADF: i32 = libc::EBADF;
    pub const INTR: i32 = libc::EINTR;
    pub const INVAL: i32 = libc::EINVAL;
    pub const LOOP: i32 = libc::ELOOP;
    pub const NAMETOOLONG: i32 = libc::ENAMETOOLONG;
    pub const NOMEM: i32 = libc::ENOMEM;
    pub const NOENT: i32 = libc::ENOENT;
    pub const NOEXEC: i32 = libc::ENOEXEC;
    pub const NOTDIR: i32 = libc::ENOTDIR;
    pub const OVERFLOW: i32 = libc::EOVERFLOW;
    pub const RANGE: i32 = libc::ERANGE;
    pub const TOOBIG: i32 = libc::E2BIG;
    pub const TXTBSY: i32 = libc::ETXTBSY;
}

pub type Result<T> = core::result::Result<T, Error>;
