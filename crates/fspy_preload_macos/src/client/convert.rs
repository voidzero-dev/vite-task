use std::alloc::Allocator;

use fspy_nostd::{BorrowedFd, CWD};
use fspy_nostd_alloc::fs::fd_path;
use fspy_protocol::access::AccessMode;
use libc::{c_char, c_int};

pub trait ToAbsolutePath {
    /// Resolves this argument to an absolute path allocated in `allocator`,
    /// or borrowed from the argument itself when it is already absolute.
    /// `None` if it has no absolute path that can be read.
    ///
    /// The result is a C string so that callers forwarding it to an exec —
    /// which needs a terminator — cannot be handed unterminated bytes;
    /// [`as_units`] gives the path without the NUL.
    ///
    /// [`as_units`]: fspy_nostd::CStr::as_units
    fn to_absolute_path<'a, A: Allocator>(
        self,
        allocator: &'a A,
    ) -> Option<fspy_nostd::CStr<'a, fspy_nostd::Fat>>
    where
        Self: 'a;
}

impl ToAbsolutePath for BorrowedFd<'_> {
    fn to_absolute_path<'a, A: Allocator>(
        self,
        allocator: &'a A,
    ) -> Option<fspy_nostd::CStr<'a, fspy_nostd::Fat>>
    where
        Self: 'a,
    {
        let mut path = fd_path(allocator, self).ok()?;
        path.push(0);
        // SAFETY: a resolved descriptor path carries no interior NUL, and
        // exactly one was appended above. The storage stays in `allocator`
        // until it is dropped, which for a per-call arena ends the call.
        Some(unsafe { fspy_nostd::CStr::from_units_with_nul_unchecked(path.leak()) })
    }
}

impl<T: ToAbsolutePath> ToAbsolutePath for Option<T> {
    fn to_absolute_path<'a, A: Allocator>(
        self,
        allocator: &'a A,
    ) -> Option<fspy_nostd::CStr<'a, fspy_nostd::Fat>>
    where
        Self: 'a,
    {
        self.and_then(|path| path.to_absolute_path(allocator))
    }
}

/// A pathname resolved against a directory descriptor, as in `openat`.
///
/// The descriptor is `None` when the caller passed `-1`. The kernel ignores
/// it for an absolute pathname and fails a relative one with `EBADF`.
///
/// The pathname is `None` when the caller passed a null pointer, which the
/// kernel fails with `EFAULT`.
pub struct PathAt<'fd, 'path>(
    pub Option<BorrowedFd<'fd>>,
    pub Option<fspy_nostd::CStr<'path, fspy_nostd::Thin>>,
);

impl PathAt<'_, '_> {
    /// Borrows raw directory-descriptor and pathname arguments.
    ///
    /// # Safety
    ///
    /// `fd` must be `-1` or remain valid while the returned value is used,
    /// and `path` must be null or point to a valid NUL-terminated string.
    #[must_use]
    pub const unsafe fn borrow_raw(fd: c_int, path: *const c_char) -> Self {
        // SAFETY: both invariants are upheld by the caller.
        Self(unsafe { BorrowedFd::try_borrow_raw(fd) }, unsafe {
            fspy_nostd::CStr::try_from_ptr(path.cast())
        })
    }
}

impl ToAbsolutePath for PathAt<'_, '_> {
    fn to_absolute_path<'a, A: Allocator>(
        self,
        allocator: &'a A,
    ) -> Option<fspy_nostd::CStr<'a, fspy_nostd::Fat>>
    where
        Self: 'a,
    {
        let counted = self.1?.count();
        let pathname = counted.as_units();

        if pathname.starts_with(b"/") {
            // Already absolute, and already NUL-terminated by the caller.
            Some(counted)
        } else {
            // A relative pathname at `-1` accesses nothing: the call fails.
            let mut base = fd_path(allocator, self.0?).ok()?;
            if !pathname.is_empty() {
                if !base.ends_with(b"/") {
                    base.push(b'/');
                }
                base.extend_from_slice(pathname);
            }
            base.push(0);
            // SAFETY: neither the directory nor the pathname carries an
            // interior NUL — both come from C strings or the kernel — and
            // exactly one was appended above. The storage stays in
            // `allocator` until it is dropped.
            Some(unsafe { fspy_nostd::CStr::from_units_with_nul_unchecked(base.leak()) })
        }
    }
}

impl ToAbsolutePath for fspy_nostd::CStr<'_, fspy_nostd::Thin> {
    fn to_absolute_path<'a, A: Allocator>(
        self,
        allocator: &'a A,
    ) -> Option<fspy_nostd::CStr<'a, fspy_nostd::Fat>>
    where
        Self: 'a,
    {
        PathAt(Some(CWD), Some(self)).to_absolute_path(allocator)
    }
}

pub trait ToAccessMode {
    /// Converts the intercepted operation's mode into an access mode.
    fn to_access_mode(self) -> AccessMode;
}

impl ToAccessMode for AccessMode {
    fn to_access_mode(self) -> AccessMode {
        self
    }
}

pub struct OpenFlags(pub c_int);
impl ToAccessMode for OpenFlags {
    fn to_access_mode(self) -> AccessMode {
        match self.0 & libc::O_ACCMODE {
            libc::O_RDWR => AccessMode::ReadWrite,
            libc::O_WRONLY => AccessMode::Write,
            _ => AccessMode::Read,
        }
    }
}
