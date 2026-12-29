use std::{
    alloc::Global,
    os::unix::{ffi::OsStrExt as _, fs::PermissionsExt as _, net::UnixListener},
};

use super::*;

/// Opens a file with `mode` as an exec of it would, after the path comes to
/// name a file with the opposite exec permission between the lookup and the
/// check.
fn open_while_replaced(mode: u32) -> Result<()> {
    let dir = temp_dir::TempDir::new().unwrap();
    let path = dir.path().join("file");
    std::fs::write(&path, b"").unwrap();
    std::fs::set_permissions(&path, std::fs::Permissions::from_mode(mode)).unwrap();
    let c_path = c_path(path.as_os_str().as_bytes(), Global).unwrap();
    let fd = openat(CWD, c_path.as_c_str(), OFlags::RDONLY, Mode::empty()).unwrap();
    std::fs::remove_file(&path).unwrap();
    std::fs::write(&path, b"").unwrap();
    std::fs::set_permissions(&path, std::fs::Permissions::from_mode(mode ^ 0o111)).unwrap();
    check_executable(fd.as_fd(), Global)
}

#[test]
fn checks_exec_permission_on_the_open_file() {
    assert_eq!(open_while_replaced(0o755), Ok(()));
    assert_eq!(open_while_replaced(0o644), Err(Error::ACCES));
}

#[test]
fn fails_a_socket_it_may_not_run_with_eacces() {
    let dir = temp_dir::TempDir::new().unwrap();
    let path = dir.path().join("socket");
    let _listener = UnixListener::bind(&path).unwrap();
    std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o644)).unwrap();
    let path = path.as_os_str().as_bytes();
    assert_eq!(open_executable(CWD, path, Global).map(drop), Err(Error::ACCES));
}
