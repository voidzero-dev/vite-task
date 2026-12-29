use core::mem::MaybeUninit;
use std::os::unix::ffi::OsStrExt as _;

use super::getcwd;
use crate::Error;

#[test]
#[expect(
    clippy::disallowed_methods,
    reason = "std::env::current_dir is the reference implementation under test"
)]
fn getcwd_returns_current_directory() {
    let expected = std::env::current_dir().unwrap();
    let mut buf = vec![MaybeUninit::uninit(); expected.as_os_str().as_bytes().len() + 1];
    let buf_ptr = buf.as_ptr().cast::<u8>();

    let actual = getcwd(&mut buf).unwrap();

    assert_eq!(actual.as_ptr().cast::<u8>(), buf_ptr);
    assert_eq!(
        actual.as_units_with_nul()[..actual.len_with_nul() - 1],
        *expected.as_os_str().as_bytes()
    );
}

#[test]
fn getcwd_rejects_an_empty_buffer() {
    assert!(matches!(getcwd(&mut []), Err(Error::RANGE)));
}

#[cfg(target_os = "macos")]
#[test]
fn fcntl_getpath_returns_descriptor_path() {
    let root = super::openat(
        crate::CWD,
        // SAFETY: the literal is NUL-terminated and static.
        unsafe { crate::CStr::<crate::Thin>::from_ptr(c"/".as_ptr().cast()) },
        super::OFlags::RDONLY,
        super::Mode::empty(),
    )
    .unwrap();
    let mut buf = [MaybeUninit::uninit(); super::PATH_MAX];
    let buf_ptr = buf.as_ptr().cast::<u8>();

    let path = super::fcntl_getpath(root.as_fd(), &mut buf).unwrap();

    assert_eq!(path.as_ptr().cast::<u8>(), buf_ptr);
    let path = path.count();
    assert_eq!(path.as_units_with_nul(), b"/\0");
}

#[cfg(target_os = "linux")]
#[test]
fn readlinkat_returns_the_initialized_target() {
    let mut buf = [MaybeUninit::uninit(); super::PATH_MAX];
    // SAFETY: the literal is NUL-terminated and lives for the call.
    let path = unsafe { crate::CStr::<crate::Thin>::from_ptr(c"/proc/self/exe".as_ptr().cast()) };

    let target = super::readlinkat(crate::CWD, path, &mut buf).unwrap();

    assert_eq!(target, std::fs::read_link("/proc/self/exe").unwrap().as_os_str().as_bytes());
}

#[test]
fn faccessat_checks_execute_permission() {
    use std::os::unix::fs::PermissionsExt as _;

    let dir = temp_dir::TempDir::new().unwrap();
    let path = dir.path().join("file");
    std::fs::write(&path, b"").unwrap();
    let c_path = std::ffi::CString::new(path.as_os_str().as_bytes()).unwrap();
    // SAFETY: `c_path` is NUL-terminated and lives for the calls.
    let c_path = unsafe { crate::CStr::<crate::Thin>::from_ptr(c_path.as_ptr().cast()) };

    assert_eq!(super::faccessat(crate::CWD, c_path, super::AccessFlags::empty()), Ok(()));
    assert_eq!(super::faccessat(crate::CWD, c_path, super::AccessFlags::X_OK), Err(Error::ACCES));
    std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o755)).unwrap();
    assert_eq!(super::faccessat(crate::CWD, c_path, super::AccessFlags::X_OK), Ok(()));
}

#[cfg(target_os = "macos")]
#[test]
fn fgetattrlist_user_access_reports_exec_permission() {
    use std::os::unix::fs::PermissionsExt as _;

    let dir = temp_dir::TempDir::new().unwrap();
    let path = dir.path().join("file");
    std::fs::write(&path, b"").unwrap();
    let c_path = std::ffi::CString::new(path.as_os_str().as_bytes()).unwrap();
    let fd = super::openat(
        crate::CWD,
        crate::CStr::<crate::Fat>::from_units_with_nul(c_path.as_bytes_with_nul()).unwrap(),
        super::OFlags::RDONLY,
        super::Mode::empty(),
    )
    .unwrap();
    for (mode, executable) in [(0o755, true), (0o644, false)] {
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(mode)).unwrap();
        let access = super::fgetattrlist_user_access(fd.as_fd()).unwrap();
        assert_eq!(access.contains(super::AccessFlags::X_OK), executable, "{mode:o}");
    }
}
