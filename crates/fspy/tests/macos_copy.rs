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
use test_utils::assert_includes;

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

/// Asserts that `source` in `folder` was read and that each of the
/// `destinations` was written. A copy may also stat either path, which is a
/// read.
#[track_caller]
fn assert_copied(accesses: &PathAccessIterable, folder: &str, destinations: &[&str]) {
    let folder = Path::new(folder);
    assert_includes(accesses, &folder.join("source"), PathAccess::Read);
    for destination in destinations {
        assert_includes(accesses, &folder.join(destination), PathAccess::Write);
    }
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
    assert_copied(&accesses, &folder, &["destination"]);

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
    assert_copied(&accesses, &folder, &["destination"]);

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
    assert_copied(&accesses, &folder, &["destination"]);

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
    assert_copied(&accesses, &folder, &["destination"]);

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
    assert_copied(&accesses, &folder, &["plain", "clone", "clone_force"]);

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
    assert_copied(&accesses, &folder, &["plain", "clone"]);

    Ok(())
}

/// A clone of a folder puts a whole folder at the destination, as a rename
/// does. With `CLONE_NOFOLLOW`, a clone of a symlink to a folder is a clone
/// of the link, a file.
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
        let link_clone = CString::new(format!("{folder}/link_clone")).unwrap();
        let dir = std::fs::File::open(&folder).unwrap();
        let dir_fd = dir.as_raw_fd();
        let source_fd = std::fs::File::open(format!("{folder}/source_folder")).unwrap();
        // SAFETY: the descriptors are open and the paths are valid C strings.
        unsafe {
            assert_eq!(libc::clonefile(source.as_ptr(), by_path.as_ptr(), 0), 0);
            assert_eq!(libc::clonefile(link.as_ptr(), by_link.as_ptr(), 0), 0);
            // `CLONE_NOFOLLOW` from `<sys/clonefile.h>`.
            assert_eq!(libc::clonefile(link.as_ptr(), link_clone.as_ptr(), 0x0001), 0);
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
    assert_includes(&accesses, &folder_path.join("source_folder"), PathAccess::ReadDir);
    for destination in ["by_path", "by_link", "by_dir", "by_descriptor"] {
        assert_includes(&accesses, &folder_path.join(destination), PathAccess::RenameTarget);
    }
    assert_includes(&accesses, &folder_path.join("link_clone"), PathAccess::Write);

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
    assert_includes(&accesses, &folder_path.join("source_folder/nested/file"), PathAccess::Read);
    for destination in ["plain", "clone"] {
        let nested = folder_path.join(destination).join("nested");
        assert_includes(&accesses, &nested, PathAccess::Mkdir);
        assert_includes(&accesses, &nested.join("file"), PathAccess::Write);
    }

    Ok(())
}
