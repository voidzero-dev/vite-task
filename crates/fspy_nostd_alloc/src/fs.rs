//! Allocating filesystem wrappers.

use allocator_api2::alloc::Allocator;
#[cfg(target_os = "macos")]
use allocator_api2::boxed::Box;
#[cfg(any(unix, target_os = "none"))]
use allocator_api2::vec::Vec;
#[cfg(any(unix, target_os = "none"))]
use fspy_nostd::{BorrowedFd, CStr, CWD, Error, Thin};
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
pub fn fcntl_getpath<A: Allocator>(
    allocator: A,
    fd: fspy_nostd::BorrowedFd<'_>,
) -> Result<CString<Thin, A>> {
    let mut bytes = path_buffer(allocator)?;
    fspy_nostd::fs::fcntl_getpath(fd, &mut bytes)?;

    // SAFETY: `fcntl_getpath` initialized a NUL-terminated string at the start
    // of `bytes`.
    Ok(unsafe { CString::from_boxed_with_nul_unchecked(Box::slice(bytes)) })
}

#[cfg(target_os = "macos")]
fn path_buffer<A: Allocator>(
    allocator: A,
) -> Result<Box<[core::mem::MaybeUninit<u8>; fspy_nostd::fs::PATH_MAX], A>> {
    let bytes =
        Box::<[core::mem::MaybeUninit<u8>; fspy_nostd::fs::PATH_MAX], A>::try_new_uninit_in(
            allocator,
        )
        .map_err(|_| Error::NOMEM)?;

    // SAFETY: an array of `MaybeUninit<u8>` requires no initialization.
    Ok(unsafe { bytes.assume_init() })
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

/// Resolves the pathname associated with an open file descriptor (or [`CWD`]),
/// allocated with `allocator`.
///
/// Returns `Ok(None)` when the descriptor is invalid or has no resolvable path
/// (`EBADF` / `ENOENT`).
///
/// # Errors
///
/// Returns [`Error::NOMEM`] if storage cannot be allocated, or any other OS
/// error reported while resolving the descriptor.
#[cfg(any(unix, target_os = "none"))]
pub fn fd_path<A: Allocator>(allocator: A, fd: BorrowedFd<'_>) -> Result<Option<CString<Fat, A>>> {
    if fd.as_raw_fd() == CWD.as_raw_fd() {
        return match getcwd(allocator) {
            Ok(path) => Ok(Some(path)),
            Err(Error::NOENT) => Ok(None),
            Err(err) => Err(err),
        };
    }

    #[cfg(any(target_os = "linux", target_os = "none"))]
    {
        let Ok(raw_fd) = u32::try_from(fd.as_raw_fd()) else {
            return Ok(None);
        };
        let mut proc_buf = [0u8; 32];
        let proc_path = format_proc_self_fd(&mut proc_buf, raw_fd);
        match readlinkat(allocator, CWD, proc_path) {
            Ok(mut bytes) => {
                bytes.try_reserve(1).map_err(|_| Error::NOMEM)?;
                bytes.push(0);
                Ok(CString::from_vec_with_nul(bytes))
            }
            Err(Error::BADF | Error::NOENT) => Ok(None),
            Err(err) => Err(err),
        }
    }

    #[cfg(target_os = "macos")]
    {
        match fcntl_getpath(allocator, fd) {
            Ok(path) => Ok(Some(path.count())),
            Err(Error::BADF | Error::NOENT) => Ok(None),
            Err(err) => Err(err),
        }
    }
}

/// Formats `/proc/self/fd/<fd>\0` into caller-provided stack storage without
/// allocating.
///
/// The 32-byte buffer always fits the 14-byte prefix, up to 10 decimal digits
/// for any `u32`, and the terminating NUL byte.
#[cfg(any(target_os = "linux", target_os = "none"))]
#[must_use]
pub fn format_proc_self_fd(buf: &mut [u8; 32], mut fd: u32) -> CStr<'_, Thin> {
    const PREFIX: &[u8] = b"/proc/self/fd/";
    let mut digits = [0u8; 10];
    let mut num_digits = 0;
    loop {
        digits[num_digits] = b'0' + (fd % 10) as u8;
        num_digits += 1;
        fd /= 10;
        if fd == 0 {
            break;
        }
    }
    let mut len = PREFIX.len();
    buf[..len].copy_from_slice(PREFIX);
    for i in (0..num_digits).rev() {
        buf[len] = digits[i];
        len += 1;
    }
    buf[len] = 0;
    // SAFETY: `buf` begins with a NUL-terminated ASCII string and remains
    // borrowed for the returned lifetime.
    unsafe { CStr::from_ptr(buf.as_ptr()) }
}

/// Resolves `path` relative to `dirfd`, leaking any newly allocated joined
/// pathname into `allocator`.
///
/// Absolute paths are returned directly without allocating. Relative paths
/// (including the empty path) return `Ok(None)` when `dirfd` is `None` or
/// cannot be resolved to a path.
///
/// # Errors
///
/// Returns [`Error::NOMEM`] if storage cannot be allocated, or any other OS
/// error from [`fd_path`].
#[cfg(any(unix, target_os = "none"))]
pub fn resolve_path_at<'a, A: Allocator>(
    allocator: &'a A,
    dirfd: Option<BorrowedFd<'_>>,
    path: CStr<'a, Thin>,
) -> Result<Option<CStr<'a, Fat>>> {
    let counted = path.count();
    let rel = counted.as_units();
    if rel.first() == Some(&b'/') {
        return Ok(Some(counted));
    }

    let Some(dirfd) = dirfd else {
        return Ok(None);
    };

    let Some(base) = fd_path(allocator, dirfd)? else {
        return Ok(None);
    };

    let bytes = if rel.is_empty() {
        base.into_units_with_nul()
    } else {
        let mut joined = base.into_units();
        let needs_sep = joined.last() != Some(&b'/');
        let extra = usize::from(needs_sep) + rel.len() + 1;
        joined.try_reserve(extra).map_err(|_| Error::NOMEM)?;
        if needs_sep {
            joined.push(b'/');
        }
        joined.extend_from_slice(rel);
        joined.push(0);
        joined
    };

    let leaked: &'a [u8] = bytes.leak();
    // SAFETY: `base` and `rel` contain no interior NULs, and `bytes` ends with
    // exactly one NUL terminator.
    Ok(Some(unsafe { CStr::from_units_with_nul_unchecked(leaked) }))
}

#[cfg(test)]
mod tests {
    #[cfg(any(unix, target_os = "none"))]
    use std::{ffi::CString as StdCString, fs::File, os::fd::AsRawFd as _};

    use allocator_api2::alloc::Global;
    #[cfg(any(unix, target_os = "none"))]
    use fspy_nostd::{BorrowedFd, CStr, CWD, Thin};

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
        let root = File::open("/").unwrap();
        // SAFETY: `root` remains open for the call.
        let root = unsafe { BorrowedFd::borrow_raw(root.as_raw_fd()) };
        let path = super::fcntl_getpath(Global, root).unwrap();

        assert_eq!(path.as_c_str().count().as_units_with_nul(), b"/\0");
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn format_proc_self_fd_formats_boundary_values() {
        let mut buf = [0u8; 32];
        assert_eq!(
            super::format_proc_self_fd(&mut buf, 0).count().as_units_with_nul(),
            b"/proc/self/fd/0\0"
        );
        assert_eq!(
            super::format_proc_self_fd(&mut buf, 1).count().as_units_with_nul(),
            b"/proc/self/fd/1\0"
        );
        assert_eq!(
            super::format_proc_self_fd(&mut buf, 42).count().as_units_with_nul(),
            b"/proc/self/fd/42\0"
        );
        assert_eq!(
            super::format_proc_self_fd(&mut buf, u32::MAX).count().as_units_with_nul(),
            b"/proc/self/fd/4294967295\0"
        );
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn readlinkat_allocates_the_complete_target() {
        // SAFETY: the literal is NUL-terminated and lives for the call.
        let path = unsafe { CStr::<Thin>::from_ptr(c"/proc/self/exe".as_ptr().cast()) };
        let target = super::readlinkat(Global, CWD, path).unwrap();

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

    #[cfg(any(unix, target_os = "none"))]
    #[test]
    fn fd_path_resolves_cwd_regular_fd_and_invalid_fd() {
        let cwd_path = super::fd_path(Global, CWD).unwrap().unwrap();
        let expected_cwd = super::getcwd(Global).unwrap();
        assert_eq!(cwd_path.as_units_with_nul(), expected_cwd.as_units_with_nul());

        let dir = tempfile::tempdir().unwrap();
        let file_path = dir.path().join("sample.txt");
        std::fs::write(&file_path, b"hi").unwrap();
        let canonical = std::fs::canonicalize(&file_path).unwrap();
        let file = File::open(&file_path).unwrap();
        // SAFETY: `file` remains open for the call.
        let file_fd = unsafe { BorrowedFd::borrow_raw(file.as_raw_fd()) };
        let resolved = super::fd_path(Global, file_fd).unwrap().unwrap();
        assert_eq!(resolved.as_units(), canonical.as_os_str().as_encoded_bytes());

        // A high descriptor number that is not open returns `Ok(None)`.
        // SAFETY: passing an unopened descriptor only triggers EBADF/ENOENT.
        let invalid_fd = unsafe { BorrowedFd::borrow_raw(999_999) };
        assert!(super::fd_path(Global, invalid_fd).unwrap().is_none());

        // `try_borrow_raw(-1)` yields `None`, matching invalid caller fds.
        // SAFETY: `-1` is explicitly handled by `try_borrow_raw`.
        assert!(unsafe { BorrowedFd::try_borrow_raw(-1) }.is_none());
    }

    #[cfg(any(unix, target_os = "none"))]
    #[test]
    fn resolve_path_at_handles_absolute_relative_empty_and_missing_dirfd() {
        let bump = crate::pooled_bump();

        // Absolute path returns directly without allocating.
        let abs_raw = c"/usr/bin/env";
        // SAFETY: static NUL-terminated literal.
        let abs = unsafe { CStr::<Thin>::from_ptr(abs_raw.as_ptr().cast()) };
        let resolved_abs = super::resolve_path_at(&bump, None, abs).unwrap().unwrap();
        assert_eq!(resolved_abs.as_units(), b"/usr/bin/env");
        assert_eq!(resolved_abs.as_ptr(), abs.as_ptr());

        // Relative path with `None` dirfd returns `Ok(None)`.
        // SAFETY: static NUL-terminated literal.
        let rel = unsafe { CStr::<Thin>::from_ptr(c"sub/file".as_ptr().cast()) };
        assert!(super::resolve_path_at(&bump, None, rel).unwrap().is_none());

        // Relative path with `Some(CWD)` joins against `getcwd`.
        let expected_cwd = super::getcwd(Global).unwrap();
        let resolved_cwd = super::resolve_path_at(&bump, Some(CWD), rel).unwrap().unwrap();
        let mut expected = expected_cwd.as_units().to_vec();
        if expected.last() != Some(&b'/') {
            expected.push(b'/');
        }
        expected.extend_from_slice(b"sub/file");
        assert_eq!(resolved_cwd.as_units(), expected.as_slice());

        // Relative path with a real directory fd.
        let dir = tempfile::tempdir().unwrap();
        let canonical_dir = std::fs::canonicalize(dir.path()).unwrap();
        let dir_file = File::open(dir.path()).unwrap();
        // SAFETY: `dir_file` stays open for the calls below.
        let dir_fd = unsafe { BorrowedFd::borrow_raw(dir_file.as_raw_fd()) };

        let resolved_dir = super::resolve_path_at(&bump, Some(dir_fd), rel).unwrap().unwrap();
        let mut expected_dir = canonical_dir.as_os_str().as_encoded_bytes().to_vec();
        expected_dir.push(b'/');
        expected_dir.extend_from_slice(b"sub/file");
        assert_eq!(resolved_dir.as_units(), expected_dir.as_slice());

        // Empty path with a directory fd returns the directory path itself.
        // SAFETY: static NUL-terminated literal.
        let empty = unsafe { CStr::<Thin>::from_ptr(c"".as_ptr().cast()) };
        let resolved_empty = super::resolve_path_at(&bump, Some(dir_fd), empty).unwrap().unwrap();
        assert_eq!(resolved_empty.as_units(), canonical_dir.as_os_str().as_encoded_bytes());

        // Joining against `/` does not double the leading slash.
        let root_file = File::open("/").unwrap();
        // SAFETY: `root_file` stays open for the call.
        let root_fd = unsafe { BorrowedFd::borrow_raw(root_file.as_raw_fd()) };
        let child = StdCString::new("etc").unwrap();
        // SAFETY: `child` is NUL-terminated for the call.
        let child_cstr = unsafe { CStr::<Thin>::from_ptr(child.as_ptr().cast()) };
        let resolved_root =
            super::resolve_path_at(&bump, Some(root_fd), child_cstr).unwrap().unwrap();
        assert_eq!(resolved_root.as_units(), b"/etc");
    }
}
