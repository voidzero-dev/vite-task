#[cfg(target_os = "macos")]
use libc::__error;
#[cfg(windows)]
use windows_sys::Win32::Foundation::{
    ERROR_FILE_NOT_FOUND, ERROR_INSUFFICIENT_BUFFER, ERROR_INVALID_DATA, ERROR_NOT_ENOUGH_MEMORY,
    GetLastError,
};

/// An error code from the operating system: an `errno` value.
///
/// The constants are the codes fspy checks for. For any other, compare
/// [`raw_os_error`](Self::raw_os_error).
#[cfg(any(target_os = "linux", target_os = "none", target_os = "macos"))]
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
#[repr(transparent)]
pub struct Error(i32);

/// An error code from the operating system: a Win32 error code, as
/// `GetLastError` returns.
///
/// The constants are the codes fspy checks for. For any other, compare
/// [`raw_os_error`](Self::raw_os_error).
#[cfg(windows)]
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
#[repr(transparent)]
pub struct Error(u32);

#[cfg(any(target_os = "linux", target_os = "none", target_os = "macos"))]
impl Error {
    /// Permission denied (`EACCES`).
    pub const ACCES: Self = Self(errno::ACCES);
    /// Bad file descriptor (`EBADF`).
    pub const BADF: Self = Self(errno::BADF);
    /// A signal interrupted the call (`EINTR`).
    pub const INTR: Self = Self(errno::INTR);
    /// Invalid argument (`EINVAL`).
    pub const INVAL: Self = Self(errno::INVAL);
    /// Too many symbolic links, or one where none may be followed (`ELOOP`).
    pub const LOOP: Self = Self(errno::LOOP);
    /// The path or a part of it is too long (`ENAMETOOLONG`).
    pub const NAMETOOLONG: Self = Self(errno::NAMETOOLONG);
    /// No such file or directory (`ENOENT`).
    pub const NOENT: Self = Self(errno::NOENT);
    /// Not a program the system can run (`ENOEXEC`).
    pub const NOEXEC: Self = Self(errno::NOEXEC);
    /// Out of memory (`ENOMEM`).
    pub const NOMEM: Self = Self(errno::NOMEM);
    /// A part of the path is not a directory (`ENOTDIR`).
    pub const NOTDIR: Self = Self(errno::NOTDIR);
    /// A value is too large for its type (`EOVERFLOW`).
    pub const OVERFLOW: Self = Self(errno::OVERFLOW);
    /// The result doesn't fit in the buffer (`ERANGE`).
    pub const RANGE: Self = Self(errno::RANGE);
    /// The argument list is too long (`E2BIG`).
    pub const TOOBIG: Self = Self(errno::TOOBIG);
    /// The program is open for writing (`ETXTBSY`).
    pub const TXTBSY: Self = Self(errno::TXTBSY);

    /// Makes an error from an `errno` value.
    #[must_use]
    pub const fn from_raw_os_error(code: i32) -> Self {
        Self(code)
    }

    /// Returns the `errno` value.
    #[must_use]
    pub const fn raw_os_error(self) -> i32 {
        self.0
    }

    /// Returns the calling thread's `errno`.
    ///
    /// Call this right after the libc call that failed. Any other call in
    /// between, such as one made by a destructor, can change `errno`.
    ///
    /// Available on macOS. Linux system calls return their error directly.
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
    /// The buffer is too small (`ERROR_INSUFFICIENT_BUFFER`).
    pub const INSUFFICIENT_BUFFER: Self = Self(ERROR_INSUFFICIENT_BUFFER);
    /// The data is not in the expected format (`ERROR_INVALID_DATA`).
    pub const INVALID_DATA: Self = Self(ERROR_INVALID_DATA);
    /// The file does not exist (`ERROR_FILE_NOT_FOUND`). When a directory in
    /// the path is missing, Windows reports `ERROR_PATH_NOT_FOUND` instead.
    pub const NOENT: Self = Self(ERROR_FILE_NOT_FOUND);
    /// Out of memory (`ERROR_NOT_ENOUGH_MEMORY`).
    pub const NOMEM: Self = Self(ERROR_NOT_ENOUGH_MEMORY);

    /// Makes an error from a Win32 error code.
    #[must_use]
    pub const fn from_raw_os_error(code: u32) -> Self {
        Self(code)
    }

    /// Returns the Win32 error code.
    #[must_use]
    pub const fn raw_os_error(self) -> u32 {
        self.0
    }

    /// Returns the calling thread's last error, from `GetLastError`.
    ///
    /// Call this right after the Win32 call that failed. Any other call in
    /// between, such as one made by a destructor, can change it.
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

/// A [`Result`](core::result::Result) with the operating system's [`Error`].
pub type Result<T> = core::result::Result<T, Error>;
