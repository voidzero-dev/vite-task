//! A program can use relative paths in a directory whose own path is hard or
//! impossible for fspy to get. Without it, fspy has no absolute path to report,
//! but the program's calls must go through as they do untraced.
//!
//! On Windows, fspy asks for the path of the directory's open handle, which
//! needs no such permission.
#![cfg(unix)]

mod test_utils;

use std::{
    env::set_current_dir,
    fs::{self, Permissions},
    os::unix::fs::PermissionsExt as _,
};

use fspy::PathAccess;
use test_log::test;
use test_utils::{assert_contains, assert_moved};

/// Without read permission, a directory can be entered and its files used by
/// name. fspy can still get its path.
#[test(tokio::test)]
async fn unreadable_cwd() -> anyhow::Result<()> {
    let tmp_dir = tempfile::tempdir()?;
    let dir = tmp_dir.path().canonicalize()?.join("dir");
    fs::create_dir(&dir)?;
    // This test binary, which lists its tests and exits successfully.
    fs::copy(std::env::current_exe()?, dir.join("tool"))?;
    fs::write(dir.join("script"), "#!./tool --list\n")?;
    fs::set_permissions(dir.join("script"), Permissions::from_mode(0o755))?;
    fs::write(dir.join("bare_script"), "#!tool --list\n")?;
    fs::set_permissions(dir.join("bare_script"), Permissions::from_mode(0o755))?;
    fs::set_permissions(&dir, Permissions::from_mode(0o311))?;

    let result = track_fn!(dir.to_str().unwrap().to_owned(), |dir: String| {
        set_current_dir(dir).unwrap();
        // Both the script and its interpreter are relative. An interpreter
        // without a slash is in the current directory too, not in `PATH`.
        for script in ["./script", "./bare_script"] {
            let output = std::process::Command::new(script).output().unwrap();
            assert!(output.status.success(), "{script}: {output:?}");
        }
    })
    .await;
    // Let the temporary directory be deleted.
    fs::set_permissions(&dir, Permissions::from_mode(0o755))?;
    let accesses = result?;
    for name in ["script", "bare_script", "tool"] {
        assert_contains(&accesses, &dir.join(name), PathAccess::Read);
    }
    Ok(())
}

/// Once in a directory, a program no longer needs permission to reach it by its
/// path, which fspy can still get.
#[test(tokio::test)]
async fn unreachable_cwd() -> anyhow::Result<()> {
    // Root bypasses directory search permission checks.
    // SAFETY: `geteuid` has no preconditions.
    if unsafe { libc::geteuid() } == 0 {
        return Ok(());
    }
    let tmp_dir = tempfile::tempdir()?;
    let parent = tmp_dir.path().join("parent");
    let dir = parent.join("dir");
    fs::create_dir_all(&dir)?;
    // This test binary, which lists its tests and exits successfully.
    fs::copy(std::env::current_exe()?, dir.join("tool"))?;
    fs::write(dir.join("script"), "#!./tool --list\n")?;
    fs::set_permissions(dir.join("script"), Permissions::from_mode(0o755))?;

    let result = track_fn!(dir.to_str().unwrap().to_owned(), |dir: String| {
        set_current_dir(&dir).unwrap();
        let parent = std::path::Path::new(&dir).parent().unwrap();
        fs::set_permissions(parent, Permissions::from_mode(0o000)).unwrap();
        let output = std::process::Command::new("./script").output().unwrap();
        assert!(output.status.success(), "{output:?}");
    })
    .await;
    // Let the temporary directory be deleted.
    fs::set_permissions(&parent, Permissions::from_mode(0o755))?;
    result?;
    Ok(())
}

/// A directory reached one step at a time can be deeper than any path the
/// kernel gives out.
#[test(tokio::test)]
async fn cwd_longer_than_path_max() -> anyhow::Result<()> {
    let tmp_dir = tempfile::tempdir()?;
    track_fn!(tmp_dir.path().to_str().unwrap().to_owned(), |dir: String| {
        set_current_dir(dir).unwrap();
        let name = "d".repeat(200);
        for _ in 0..=usize::try_from(libc::PATH_MAX).unwrap() / name.len() {
            fs::create_dir(&name).unwrap();
            set_current_dir(&name).unwrap();
        }
        fs::write("file", "").unwrap();
        fs::metadata("file").unwrap();
        // A caller of `readdir` tells the end of the directory from an error
        // by whether `errno` changed.
        // SAFETY: the path is a valid C string
        let dir = unsafe { libc::opendir(c".".as_ptr()) };
        assert!(!dir.is_null());
        nix::errno::Errno::clear();
        // SAFETY: `dir` is an open directory stream
        while !unsafe { libc::readdir(dir) }.is_null() {}
        assert_eq!(nix::errno::Errno::last_raw(), 0);
        // SAFETY: `dir` is open and not used again
        unsafe { libc::closedir(dir) };
    })
    .await?;
    Ok(())
}

/// A file moved out of a directory whose path fspy can't get is still recorded
/// at its new path.
#[test(tokio::test)]
async fn move_out_of_cwd_longer_than_path_max() -> anyhow::Result<()> {
    let tmp_dir = tempfile::tempdir()?;
    let tmp_path = tmp_dir.path().canonicalize()?;
    let accesses = track_fn!(tmp_path.to_str().unwrap().to_owned(), |dir: String| {
        set_current_dir(&dir).unwrap();
        let name = "d".repeat(200);
        for _ in 0..=usize::try_from(libc::PATH_MAX).unwrap() / name.len() {
            fs::create_dir(&name).unwrap();
            set_current_dir(&name).unwrap();
        }
        fs::write("file", "").unwrap();
        fs::rename("file", std::path::Path::new(&dir).join("moved")).unwrap();
    })
    .await?;
    assert_moved(&accesses, std::path::Path::new(""), &tmp_path.join("moved"));
    Ok(())
}
