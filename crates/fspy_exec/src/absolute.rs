use alloc::vec::Vec;
use core::alloc::Allocator;

use fspy_nostd::{BorrowedFd, Error, Result};
use fspy_nostd_alloc::{fs::fd_path, to_vec_in};

/// Makes `path` absolute, starting a relative one at the directory open at
/// `cwd`.
///
/// Like `std::path::absolute`, this drops `.` components and repeated slashes,
/// keeps `..` and a trailing slash, and doesn't follow symlinks. The result
/// lives in `allocator`.
///
/// # Errors
///
/// Fails for an empty path, with `EINVAL`, and with the error from getting the
/// directory's path.
pub fn absolute<A: Allocator>(
    path: &[u8],
    cwd: BorrowedFd<'_>,
    allocator: A,
) -> Result<Vec<u8, A>> {
    if path.is_empty() {
        return Err(Error::INVAL);
    }
    let mut absolute =
        if path.starts_with(b"/") { to_vec_in(b"/", allocator) } else { fd_path(allocator, cwd)? };
    let components = path.split(|&byte| byte == b'/');
    for component in components.filter(|component| !matches!(*component, b"" | b".")) {
        if absolute.last() != Some(&b'/') {
            absolute.push(b'/');
        }
        absolute.extend_from_slice(component);
    }
    if path.ends_with(b"/") && absolute.last() != Some(&b'/') {
        absolute.push(b'/');
    }
    Ok(absolute)
}

#[cfg(test)]
mod tests {
    use std::{
        alloc::Global,
        fs::File,
        os::{fd::AsRawFd as _, unix::ffi::OsStrExt as _},
    };

    use fspy_nostd::CWD;

    use super::*;

    #[test]
    fn matches_std_in_the_current_directory() {
        for path in [
            "foo",
            "./foo",
            "foo/./bar",
            "foo//bar",
            "../foo",
            "foo/",
            ".",
            "./",
            "",
            "/",
            "/foo",
            "/./foo//bar/",
        ] {
            assert_eq!(
                absolute(path.as_bytes(), CWD, Global).ok().as_deref(),
                std::path::absolute(path).ok().as_ref().map(|path| path.as_os_str().as_bytes()),
                "{path}",
            );
        }
    }

    #[test]
    fn starts_at_the_open_directory() {
        let dir = tempfile::tempdir().unwrap();
        let expected = dir.path().canonicalize().unwrap().join("foo");
        let dir = File::open(dir.path()).unwrap();
        // SAFETY: `dir` stays open for the call.
        let fd = unsafe { BorrowedFd::borrow_raw(dir.as_raw_fd()) };
        assert_eq!(absolute(b"./foo", fd, Global).unwrap(), expected.as_os_str().as_bytes());
        assert_eq!(absolute(b"/foo", fd, Global).unwrap(), b"/foo");
    }
}
