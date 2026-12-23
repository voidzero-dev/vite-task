//! Allocating filesystem wrappers.

#[cfg(target_os = "macos")]
use alloc::boxed::Box;
#[cfg(any(unix, target_os = "none"))]
use alloc::vec::Vec;
use core::alloc::Allocator;
#[cfg(target_os = "macos")]
use core::alloc::Layout;

#[cfg(any(unix, target_os = "none"))]
use fspy_nostd::BorrowedFd;
#[cfg(any(target_os = "linux", target_os = "none"))]
use fspy_nostd::CStr;
#[cfg(any(unix, target_os = "none"))]
use fspy_nostd::Error;
#[cfg(any(target_os = "linux", target_os = "none", target_os = "macos"))]
use fspy_nostd::Thin;
#[cfg(windows)]
use fspy_nostd::{BorrowedHandle, WideCStr};
use fspy_nostd::{Fat, Result};

#[cfg(any(unix, target_os = "none"))]
use crate::CString;
#[cfg(windows)]
use crate::{
    OsCString,
    windows::{INITIAL_WIDE_LEN, alloc_wide_c_string_in},
};

/// Returns the absolute pathname of the current working directory, allocated
/// with `allocator`.
///
/// # Errors
///
/// Returns [`Error::NOMEM`] if storage cannot be allocated, or the error from
/// [`fspy_nostd::fs::getcwd`].
#[cfg(any(unix, target_os = "none"))]
pub fn getcwd<A: Allocator>(allocator: A) -> Result<CString<Fat, A>> {
    let mut bytes = Vec::new_in(allocator);
    bytes.try_reserve_exact(fspy_nostd::fs::PATH_MAX).map_err(|_| Error::NOMEM)?;
    let initialized =
        fspy_nostd::fs::getcwd(&mut bytes.spare_capacity_mut()[..fspy_nostd::fs::PATH_MAX])?
            .len_with_nul();

    // SAFETY: `getcwd` initialized this prefix.
    unsafe { bytes.set_len(initialized) };

    // SAFETY: `getcwd` returned one C string including its terminating NUL.
    Ok(unsafe { CString::from_vec_with_nul_unchecked(bytes) })
}

/// Returns the path of the open file `fd`, or of the current directory if that
/// is [`CWD`](fspy_nostd::CWD), without a NUL, allocated with `allocator`.
///
/// # Errors
///
/// Returns [`Error::NOMEM`] if storage cannot be allocated, or the error from
/// getting the path.
#[cfg(any(unix, target_os = "none"))]
pub fn fd_path<A: Allocator>(allocator: A, fd: BorrowedFd<'_>) -> Result<Vec<u8, A>> {
    if fd.as_raw_fd() == fspy_nostd::CWD.as_raw_fd() {
        return getcwd(allocator).map(CString::into_units);
    }
    #[cfg(target_os = "macos")]
    return Ok(fcntl_getpath(allocator, fd)?.count().into_units());
    #[cfg(not(target_os = "macos"))]
    {
        const PREFIX: &[u8] = b"/proc/self/fd/";
        let mut digits = itoa::Buffer::new();
        let digits = digits.format(fd.as_raw_fd()).as_bytes();
        let mut link = [0u8; PREFIX.len() + <i32 as itoa::Integer>::MAX_STR_LEN + 1];
        link[..PREFIX.len()].copy_from_slice(PREFIX);
        link[PREFIX.len()..][..digits.len()].copy_from_slice(digits);
        // SAFETY: the zeroed buffer NUL-terminates the link path, and lives
        // for the call.
        let link = unsafe { CStr::<Thin>::from_ptr(link.as_ptr()) };
        readlinkat(allocator, fspy_nostd::CWD, link)
    }
}

/// Returns the target of `path` relative to `dirfd`, allocated with
/// `allocator`.
///
/// The buffer grows and retries when `readlinkat` fills it, because the
/// underlying operation does not otherwise distinguish an exact fit from a
/// truncated result.
///
/// # Errors
///
/// Returns [`Error::NOMEM`] if storage cannot be allocated, or the error from
/// [`fspy_nostd::fs::readlinkat`].
#[cfg(any(target_os = "linux", target_os = "none"))]
pub fn readlinkat<A: Allocator>(
    allocator: A,
    dirfd: BorrowedFd<'_>,
    path: CStr<'_, Thin>,
) -> Result<Vec<u8, A>> {
    let mut bytes = Vec::new_in(allocator);
    bytes.try_reserve_exact(fspy_nostd::fs::PATH_MAX).map_err(|_| Error::NOMEM)?;

    loop {
        let capacity = bytes.capacity();
        let initialized =
            fspy_nostd::fs::readlinkat(dirfd, path, bytes.spare_capacity_mut())?.len();
        if initialized < capacity {
            // SAFETY: `readlinkat` initialized this prefix.
            unsafe { bytes.set_len(initialized) };
            return Ok(bytes);
        }

        // The length remains zero, so reserve the desired total capacity.
        let next_capacity = capacity.checked_mul(2).ok_or(Error::NOMEM)?;
        bytes.try_reserve_exact(next_capacity).map_err(|_| Error::NOMEM)?;
    }
}

/// Returns the path associated with `fd`, allocated with `allocator`.
///
/// The returned C string remains thin because `F_GETPATH` reports no length.
///
/// # Errors
///
/// Returns [`Error::NOMEM`] if storage cannot be allocated, or the error from
/// [`fspy_nostd::fs::fcntl_getpath`].
#[cfg(target_os = "macos")]
pub fn fcntl_getpath<A: Allocator>(allocator: A, fd: BorrowedFd<'_>) -> Result<CString<Thin, A>> {
    let mut bytes = path_buffer(allocator)?;
    fspy_nostd::fs::fcntl_getpath(fd, &mut bytes)?;

    // SAFETY: `fcntl_getpath` initialized a NUL-terminated string at the start
    // of `bytes`.
    Ok(unsafe { CString::from_boxed_with_nul_unchecked(bytes) })
}

#[cfg(target_os = "macos")]
fn path_buffer<A: Allocator>(
    allocator: A,
) -> Result<Box<[core::mem::MaybeUninit<u8>; fspy_nostd::fs::PATH_MAX], A>> {
    let layout = Layout::new::<[core::mem::MaybeUninit<u8>; fspy_nostd::fs::PATH_MAX]>();
    let ptr = allocator.allocate(layout).map_err(|_| Error::NOMEM)?;
    // SAFETY: `ptr` was allocated in `allocator` with `layout`, and
    // `[MaybeUninit<u8>; PATH_MAX]` requires no initialization.
    Ok(unsafe { Box::from_non_null_in(ptr.cast(), allocator) })
}

/// Queries the normalized final path for `file` via
/// [`fspy_nostd::fs::get_final_path_name`], allocated with `allocator`.
///
/// The buffer starts at `MAX_PATH` (260 UTF-16 code units) and doubles up to
/// the Win32 extended-length path cap (32,768 UTF-16 code units including NUL)
/// while [`fspy_nostd::fs::get_final_path_name`] reports
/// [`fspy_nostd::Error::INSUFFICIENT_BUFFER`].
///
/// # Errors
///
/// Returns [`fspy_nostd::Error::NOMEM`] if storage cannot be allocated, or the
/// error from [`fspy_nostd::fs::get_final_path_name`].
#[cfg(windows)]
pub fn get_final_path_name_in<A: Allocator>(
    file: BorrowedHandle<'_>,
    allocator: A,
) -> Result<OsCString<Fat, A>> {
    alloc_wide_c_string_in(allocator, INITIAL_WIDE_LEN, |buf| {
        fspy_nostd::fs::get_final_path_name(file, buf)
    })
}

/// Combines two Windows paths via [`fspy_nostd::fs::combine_paths`], allocated
/// with `allocator`.
///
/// The buffer starts at `MAX_PATH` (260 UTF-16 code units) and doubles up to
/// the Win32 extended-length path cap (32,768 UTF-16 code units including NUL)
/// while [`fspy_nostd::fs::combine_paths`] reports
/// [`fspy_nostd::Error::INSUFFICIENT_BUFFER`].
///
/// # Errors
///
/// Returns [`fspy_nostd::Error::NOMEM`] if storage cannot be allocated, or the
/// error from [`fspy_nostd::fs::combine_paths`].
#[cfg(windows)]
pub fn combine_paths_in<R1: Copy, R2: Copy, A: Allocator>(
    base: WideCStr<'_, R1>,
    more: WideCStr<'_, R2>,
    allocator: A,
) -> Result<OsCString<Fat, A>> {
    alloc_wide_c_string_in(allocator, INITIAL_WIDE_LEN, |buf| {
        fspy_nostd::fs::combine_paths(base, more, buf)
    })
}

#[cfg(test)]
mod tests {
    use alloc::alloc::Global;

    #[cfg(any(unix, target_os = "none"))]
    #[test]
    fn getcwd_allocates_a_c_string() {
        let path = super::getcwd(Global).unwrap();
        let mut buffer = [core::mem::MaybeUninit::uninit(); fspy_nostd::fs::PATH_MAX];
        let expected = fspy_nostd::fs::getcwd(&mut buffer).unwrap();
        let expected = expected.as_units_with_nul();

        assert_eq!(path.as_c_str().as_units_with_nul(), expected);
        assert_eq!(path.as_units(), &expected[..expected.len() - 1]);
        assert_eq!(path.as_units_with_nul(), expected);
        assert_eq!(path.into_units().as_slice(), &expected[..expected.len() - 1]);

        let path = super::getcwd(Global).unwrap();
        assert_eq!(path.into_units_with_nul().as_slice(), expected);
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn fcntl_getpath_allocates_a_thin_c_string() {
        use std::{fs::File, os::fd::AsRawFd as _};

        let root = File::open("/").unwrap();
        // SAFETY: `root` remains open for the call.
        let root = unsafe { fspy_nostd::BorrowedFd::borrow_raw(root.as_raw_fd()) };
        let path = super::fcntl_getpath(Global, root).unwrap();

        assert_eq!(path.as_c_str().count().as_units_with_nul(), b"/\0");
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn readlinkat_allocates_the_complete_target() {
        // SAFETY: the literal is NUL-terminated and lives for the call.
        let path = unsafe {
            fspy_nostd::CStr::<fspy_nostd::Thin>::from_ptr(c"/proc/self/exe".as_ptr().cast())
        };
        let target = super::readlinkat(Global, fspy_nostd::CWD, path).unwrap();

        assert_eq!(
            target.as_slice(),
            std::fs::read_link("/proc/self/exe").unwrap().as_os_str().as_encoded_bytes()
        );
    }

    #[cfg(windows)]
    #[test]
    fn get_final_path_name_in_handles_short_and_long_paths() {
        use std::{
            ffi::OsString,
            fs::File,
            os::windows::{ffi::OsStringExt as _, io::AsRawHandle as _},
        };

        for name in ["foo".to_owned(), "a".repeat(255)] {
            let tmpdir = tempfile::tempdir().unwrap();
            let expected = tmpdir.path().canonicalize().unwrap().join(&name);
            let file = File::create(&expected).unwrap();
            // SAFETY: `file` stays open for the duration of this loop body.
            let handle = unsafe { fspy_nostd::BorrowedHandle::borrow_raw(file.as_raw_handle()) };

            let global = super::get_final_path_name_in(handle, Global).unwrap();
            assert_eq!(OsString::from_wide(global.as_units()), expected.as_os_str());

            let pooled = super::get_final_path_name_in(handle, crate::pooled_bump()).unwrap();
            assert_eq!(pooled.as_units_with_nul(), global.as_units_with_nul());
        }
    }

    #[cfg(windows)]
    #[test]
    fn combine_paths_in_joins_and_grows_for_long_paths() {
        use std::{ffi::OsString, os::windows::ffi::OsStringExt as _};

        let combined = super::combine_paths_in(
            fspy_nostd::wide_cstr!(r"C:\foo"),
            fspy_nostd::wide_cstr!(r"bar\baz"),
            crate::pooled_bump(),
        )
        .unwrap();
        assert_eq!(OsString::from_wide(combined.as_units()), OsString::from(r"C:\foo\bar\baz"));

        // Exceeds INITIAL_WIDE_LEN (260) to exercise the grow-and-retry path.
        let mut long_more: Vec<u16> = std::iter::repeat_n(u16::from(b'a'), 150)
            .chain(std::iter::once(u16::from(b'\\')))
            .chain(std::iter::repeat_n(u16::from(b'b'), 150))
            .collect();
        long_more.push(0);
        let long_more = fspy_nostd::WideCStr::<fspy_nostd::Fat>::from_units_with_nul(&long_more)
            .expect("NUL-terminated wide string");
        let long_combined = super::combine_paths_in(
            fspy_nostd::wide_cstr!(r"C:\foo"),
            long_more,
            crate::pooled_bump(),
        )
        .unwrap();
        let mut expected_long = OsString::from(r"\\?\C:\foo\");
        expected_long.push("a".repeat(150));
        expected_long.push(r"\");
        expected_long.push("b".repeat(150));
        assert_eq!(OsString::from_wide(long_combined.as_units()), expected_long);
    }
}
