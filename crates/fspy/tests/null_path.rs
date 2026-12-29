//! A call given a null path fails with `EFAULT`, and `freopen` takes one to
//! change its stream's mode. The interposers must forward the null instead of
//! reading through it, which aborts the program.
//!
//! Only Unix takes paths as C strings that libc hands to the kernel unread.
#![cfg(unix)]

mod test_utils;

use std::{io::Error, ptr::null};

use libc::{c_char, c_int};
use test_log::test;

/// Asserts that a call failed with `EFAULT`.
#[track_caller]
fn assert_efault(ret: c_int) {
    assert_eq!(ret, -1);
    assert_eq!(Error::last_os_error().raw_os_error(), Some(libc::EFAULT));
}

#[test(tokio::test)]
async fn null_paths_fail_with_efault() -> anyhow::Result<()> {
    track_fn!((), |(): ()| {
        const CWD: c_int = libc::AT_FDCWD;
        // Read at run time, so the compiler can't see that it is null.
        let path = std::hint::black_box(null::<c_char>());
        let other = c"fspy_test_not_exist".as_ptr();
        let argv = [other, null()];
        let mut stat = std::mem::MaybeUninit::<libc::stat>::uninit();
        // SAFETY: the kernel checks the null path and fails the call; every
        // other argument is valid.
        unsafe {
            assert_efault(libc::open(path, libc::O_RDONLY));
            assert_efault(libc::openat(CWD, path, libc::O_RDONLY));
            assert_efault(libc::access(path, libc::F_OK));
            assert_efault(libc::faccessat(CWD, path, libc::F_OK, 0));
            assert_efault(libc::stat(path, stat.as_mut_ptr()));
            assert_efault(libc::lstat(path, stat.as_mut_ptr()));
            assert_efault(libc::fstatat(CWD, path, stat.as_mut_ptr(), 0));
            assert_efault(libc::mkdir(path, 0o755));
            assert_efault(libc::mkdirat(CWD, path, 0o755));
            assert_efault(libc::rename(path, path));
            assert_efault(libc::renameat(CWD, path, CWD, path));
            assert_efault(libc::link(path, path));
            assert_efault(libc::linkat(CWD, path, CWD, path, 0));
            assert_efault(libc::symlink(other, path));
            assert_efault(libc::symlinkat(other, CWD, path));
            assert_efault(libc::execve(path, argv.as_ptr(), argv[1..].as_ptr()));
            let mut pid = 0;
            let error = libc::posix_spawn(
                &raw mut pid,
                path,
                null(),
                null(),
                argv.as_ptr().cast(),
                argv[1..].as_ptr().cast(),
            );
            assert_eq!(error, libc::EFAULT);
        }
    })
    .await?;
    Ok(())
}

/// The calls that only macOS has: the clones, and the `open` that
/// `copyfile(3)` uses.
#[cfg(target_os = "macos")]
#[test(tokio::test)]
async fn null_paths_of_macos_copies_fail_with_efault() -> anyhow::Result<()> {
    unsafe extern "C" {
        fn open_dprotected_np(
            path: *const c_char,
            flags: c_int,
            class: c_int,
            dpflags: c_int,
            ...
        ) -> c_int;
    }

    let tmp_dir = tempfile::tempdir()?;
    let source = tmp_dir.path().join("source");
    std::fs::write(&source, "")?;
    track_fn!(source.to_str().unwrap().to_owned(), |source: String| {
        use std::os::fd::AsRawFd as _;
        const CWD: c_int = libc::AT_FDCWD;
        // Read at run time, so the compiler can't see that it is null.
        let path = std::hint::black_box(null::<c_char>());
        let source_file = std::fs::File::open(&source).unwrap();
        let source = std::ffi::CString::new(source).unwrap();
        let source = source.as_ptr();
        // SAFETY: the kernel checks the null path and fails the call; every
        // other argument is valid.
        unsafe {
            assert_efault(libc::clonefile(path, path, 0));
            assert_efault(libc::clonefile(source, path, 0));
            assert_efault(libc::clonefileat(CWD, path, CWD, path, 0));
            assert_efault(libc::clonefileat(CWD, source, CWD, path, 0));
            assert_efault(libc::fclonefileat(source_file.as_raw_fd(), CWD, path, 0));
            assert_efault(open_dprotected_np(path, libc::O_RDONLY, 0, 0));
        }
    })
    .await?;
    Ok(())
}

#[test(tokio::test)]
async fn freopen_with_null_path() -> anyhow::Result<()> {
    let tmp_dir = tempfile::tempdir()?;
    let file = tmp_dir.path().join("file");
    std::fs::write(&file, "")?;
    track_fn!(file.to_str().unwrap().to_owned(), |file: String| {
        let file = std::ffi::CString::new(file).unwrap();
        // SAFETY: the path and modes are valid C strings, and `freopen` takes
        // a null path and an open stream.
        unsafe {
            let stream = libc::fopen(file.as_ptr(), c"r+".as_ptr());
            assert!(!stream.is_null());
            let stream = libc::freopen(null(), c"r".as_ptr(), stream);
            assert!(!stream.is_null(), "{}", Error::last_os_error());
            libc::fclose(stream);
        }
    })
    .await?;
    Ok(())
}
