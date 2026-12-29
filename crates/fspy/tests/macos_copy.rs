//! The macOS calls that copy a file without opening its destination:
//! `clonefile(2)` and its variants, which `std::fs::copy` uses on APFS, and
//! `copyfile(3)`, which clones with `clonefileat` or opens its destination
//! with `open_dprotected_np`. Each test copies `source` in a temp folder,
//! which is on APFS, so the clones succeed.

#![cfg(target_os = "macos")]
mod test_utils;

use std::{fs, path::Path};

use fspy::{PathAccess, PathAccessIterable};
use tempfile::TempDir;
use test_log::test;
use test_utils::{assert_copied, assert_includes};

/// `COPYFILE_ALL` from `<copyfile.h>`, which `libc` leaves out: the data and
/// the metadata.
const COPYFILE_ALL: libc::copyfile_flags_t = libc::COPYFILE_METADATA | libc::COPYFILE_DATA;

/// A temp folder holding the file `source`, with the folder's real path as a
/// string: a descriptor's path is its real path, and `TMPDIR` is under the
/// `/var` link.
fn folder_with_source() -> anyhow::Result<(TempDir, String)> {
    let tmp_dir = tempfile::tempdir()?;
    let tmp_path = tmp_dir.path().canonicalize()?;
    fs::write(tmp_path.join("source"), "content")?;
    let tmp_path = tmp_path.to_str().unwrap().to_owned();
    Ok((tmp_dir, tmp_path))
}

/// Asserts that `source` in `folder` was read and that `destination` was
/// written, by opening both.
#[track_caller]
fn assert_copied_by_opening(accesses: &PathAccessIterable, folder: &str, destination: &str) {
    let folder = Path::new(folder);
    assert_includes(accesses, &folder.join("source"), PathAccess::Read);
    assert_includes(accesses, &folder.join(destination), PathAccess::Write);
}

/// Asserts that `source` in `folder` was copied to `destination` in one call.
#[track_caller]
fn assert_cloned(accesses: &PathAccessIterable, folder: &str, destination: &str) {
    let folder = Path::new(folder);
    assert_copied(accesses, &folder.join("source"), &folder.join(destination));
}

#[test(tokio::test)]
async fn clonefile() -> anyhow::Result<()> {
    let (_tmp_dir, folder) = folder_with_source()?;
    let accesses = track_fn!(folder.clone(), |folder: String| {
        use std::ffi::CString;
        let source = CString::new(format!("{folder}/source")).unwrap();
        let destination = CString::new(format!("{folder}/destination")).unwrap();
        // SAFETY: the paths are valid C strings.
        assert_eq!(unsafe { libc::clonefile(source.as_ptr(), destination.as_ptr(), 0) }, 0);
    })
    .await?;
    assert_cloned(&accesses, &folder, "destination");

    Ok(())
}

/// Both paths relative to a descriptor for their folder.
#[test(tokio::test)]
async fn clonefileat() -> anyhow::Result<()> {
    let (_tmp_dir, folder) = folder_with_source()?;
    let accesses = track_fn!(folder.clone(), |folder: String| {
        use std::os::fd::AsRawFd as _;
        let dir = std::fs::File::open(folder).unwrap();
        let dir_fd = dir.as_raw_fd();
        // SAFETY: the descriptor is open and the names are valid C strings.
        let result = unsafe {
            libc::clonefileat(dir_fd, c"source".as_ptr(), dir_fd, c"destination".as_ptr(), 0)
        };
        assert_eq!(result, 0);
    })
    .await?;
    assert_cloned(&accesses, &folder, "destination");

    Ok(())
}

/// The source by descriptor, and the destination relative to a descriptor
/// for its folder.
#[test(tokio::test)]
async fn fclonefileat() -> anyhow::Result<()> {
    let (_tmp_dir, folder) = folder_with_source()?;
    let accesses = track_fn!(folder.clone(), |folder: String| {
        use std::os::fd::AsRawFd as _;
        let source = std::fs::File::open(format!("{folder}/source")).unwrap();
        let dir = std::fs::File::open(folder).unwrap();
        // SAFETY: the descriptors are open and the name is a valid C string.
        let result = unsafe {
            libc::fclonefileat(source.as_raw_fd(), dir.as_raw_fd(), c"destination".as_ptr(), 0)
        };
        assert_eq!(result, 0);
    })
    .await?;
    assert_cloned(&accesses, &folder, "destination");

    Ok(())
}

/// `std::fs::copy` clones with `fclonefileat` where the file system can.
#[test(tokio::test)]
async fn std_fs_copy() -> anyhow::Result<()> {
    let (_tmp_dir, folder) = folder_with_source()?;
    let accesses = track_fn!(folder.clone(), |folder: String| {
        std::fs::copy(format!("{folder}/source"), format!("{folder}/destination")).unwrap();
    })
    .await?;
    assert_cloned(&accesses, &folder, "destination");

    Ok(())
}

/// `copyfile(3)` by path: a plain copy, a clone that may fall back to a
/// copy, and a clone that may not.
#[test(tokio::test)]
async fn copyfile() -> anyhow::Result<()> {
    let (_tmp_dir, folder) = folder_with_source()?;
    let accesses = track_fn!(folder.clone(), |folder: String| {
        use std::{ffi::CString, ptr::null_mut};
        let source = CString::new(format!("{folder}/source")).unwrap();
        for (name, flags) in [
            ("plain", COPYFILE_ALL),
            ("clone", COPYFILE_ALL | libc::COPYFILE_CLONE),
            ("clone_force", libc::COPYFILE_CLONE_FORCE),
        ] {
            let destination = CString::new(format!("{folder}/{name}")).unwrap();
            // SAFETY: the paths are valid C strings, and the state may be null.
            let result =
                unsafe { libc::copyfile(source.as_ptr(), destination.as_ptr(), null_mut(), flags) };
            assert_eq!(result, 0, "copyfile to {name}");
        }
    })
    .await?;
    assert_copied_by_opening(&accesses, &folder, "plain");
    assert_cloned(&accesses, &folder, "clone");
    assert_cloned(&accesses, &folder, "clone_force");

    Ok(())
}

/// `fcopyfile` by descriptors the caller opened: a plain copy, and one asking
/// for a clone, which `fcopyfile` can't make.
#[test(tokio::test)]
async fn fcopyfile() -> anyhow::Result<()> {
    let (_tmp_dir, folder) = folder_with_source()?;
    let accesses = track_fn!(folder.clone(), |folder: String| {
        use std::{os::fd::AsRawFd as _, ptr::null_mut};
        let source = std::fs::File::open(format!("{folder}/source")).unwrap();
        for (name, flags) in
            [("plain", COPYFILE_ALL), ("clone", COPYFILE_ALL | libc::COPYFILE_CLONE)]
        {
            let destination = std::fs::File::create(format!("{folder}/{name}")).unwrap();
            // SAFETY: the descriptors are open, and the state may be null.
            let result = unsafe {
                libc::fcopyfile(source.as_raw_fd(), destination.as_raw_fd(), null_mut(), flags)
            };
            assert_eq!(result, 0, "fcopyfile to {name}");
        }
    })
    .await?;
    assert_copied_by_opening(&accesses, &folder, "plain");
    assert_copied_by_opening(&accesses, &folder, "clone");

    Ok(())
}

/// A clone of a folder, or of a symlink to one, is recorded like a clone of a
/// file.
#[test(tokio::test)]
async fn clone_folder() -> anyhow::Result<()> {
    let (_tmp_dir, folder) = folder_with_source()?;
    let folder_path = Path::new(&folder);
    fs::create_dir(folder_path.join("source_folder"))?;
    fs::write(folder_path.join("source_folder/file"), "content")?;
    std::os::unix::fs::symlink("source_folder", folder_path.join("link"))?;
    let accesses = track_fn!(folder.clone(), |folder: String| {
        use std::{ffi::CString, os::fd::AsRawFd as _};
        let source = CString::new(format!("{folder}/source_folder")).unwrap();
        let link = CString::new(format!("{folder}/link")).unwrap();
        let by_path = CString::new(format!("{folder}/by_path")).unwrap();
        let by_link = CString::new(format!("{folder}/by_link")).unwrap();
        let dir = std::fs::File::open(&folder).unwrap();
        let dir_fd = dir.as_raw_fd();
        let source_fd = std::fs::File::open(format!("{folder}/source_folder")).unwrap();
        // SAFETY: the descriptors are open and the paths are valid C strings.
        unsafe {
            assert_eq!(libc::clonefile(source.as_ptr(), by_path.as_ptr(), 0), 0);
            assert_eq!(libc::clonefile(link.as_ptr(), by_link.as_ptr(), 0), 0);
            assert_eq!(
                libc::clonefileat(dir_fd, c"source_folder".as_ptr(), dir_fd, c"by_dir".as_ptr(), 0),
                0
            );
            assert_eq!(
                libc::fclonefileat(source_fd.as_raw_fd(), dir_fd, c"by_descriptor".as_ptr(), 0),
                0
            );
        }
    })
    .await?;
    for (source, destination) in [
        ("source_folder", "by_path"),
        ("link", "by_link"),
        ("source_folder", "by_dir"),
        ("source_folder", "by_descriptor"),
    ] {
        assert_copied(&accesses, &folder_path.join(source), &folder_path.join(destination));
    }

    Ok(())
}

/// `copyfile(3)` of a folder copies, or clones, each file under it.
#[test(tokio::test)]
async fn copyfile_recursive() -> anyhow::Result<()> {
    let (_tmp_dir, folder) = folder_with_source()?;
    let folder_path = Path::new(&folder);
    fs::create_dir_all(folder_path.join("source_folder/nested"))?;
    fs::write(folder_path.join("source_folder/nested/file"), "content")?;
    let accesses = track_fn!(folder.clone(), |folder: String| {
        use std::{ffi::CString, ptr::null_mut};
        let source = CString::new(format!("{folder}/source_folder")).unwrap();
        for (name, flags) in
            [("plain", COPYFILE_ALL), ("clone", COPYFILE_ALL | libc::COPYFILE_CLONE)]
        {
            let destination = CString::new(format!("{folder}/{name}")).unwrap();
            let flags = flags | libc::COPYFILE_RECURSIVE;
            // SAFETY: the paths are valid C strings, and the state may be null.
            let result =
                unsafe { libc::copyfile(source.as_ptr(), destination.as_ptr(), null_mut(), flags) };
            assert_eq!(result, 0, "copyfile to {name}");
        }
    })
    .await?;
    for destination in ["plain", "clone"] {
        assert_includes(
            &accesses,
            &folder_path.join(destination).join("nested"),
            PathAccess::Mkdir,
        );
    }
    let file = Path::new("nested/file");
    let source = folder_path.join("source_folder").join(file);
    assert_includes(&accesses, &source, PathAccess::Read);
    assert_includes(&accesses, &folder_path.join("plain").join(file), PathAccess::Write);
    assert_copied(&accesses, &source, &folder_path.join("clone").join(file));

    Ok(())
}
