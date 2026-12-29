//! `fopen` and `freopen` are recorded by the access their mode asks for.

mod test_utils;

use std::{ffi::CString, fs};

use fspy::PathAccess;
use test_log::test;
use test_utils::assert_contains;

#[test(tokio::test)]
async fn recorded_by_mode() -> anyhow::Result<()> {
    let tmp_dir = tempfile::tempdir()?;
    let dir = tmp_dir.path().canonicalize()?;
    for name in ["read", "write", "read_write", "reopened"] {
        fs::write(dir.join(name), "")?;
    }
    let accesses = track_fn!(dir.to_str().unwrap().to_owned(), |dir: String| {
        let path =
            |name| CString::new(format!("{dir}{}{name}", std::path::MAIN_SEPARATOR)).unwrap();
        // SAFETY: the paths and modes are valid C strings, and each stream is
        // open when it is reopened or closed.
        unsafe {
            for (name, mode) in [("read", c"r"), ("write", c"w"), ("read_write", c"r+")] {
                let stream = libc::fopen(path(name).as_ptr(), mode.as_ptr());
                assert!(!stream.is_null(), "{name}: {}", std::io::Error::last_os_error());
                let stream = libc::freopen(path("reopened").as_ptr(), c"r+".as_ptr(), stream);
                assert!(!stream.is_null(), "{name}: {}", std::io::Error::last_os_error());
                libc::fclose(stream);
            }
        }
    })
    .await?;
    assert_contains(&accesses, &dir.join("read"), PathAccess::Read);
    assert_contains(&accesses, &dir.join("write"), PathAccess::Write);
    assert_contains(&accesses, &dir.join("read_write"), PathAccess::ReadWrite);
    assert_contains(&accesses, &dir.join("reopened"), PathAccess::ReadWrite);
    Ok(())
}
