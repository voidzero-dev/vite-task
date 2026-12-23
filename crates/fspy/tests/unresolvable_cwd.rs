//! A program can use relative paths in a directory whose own path it can't
//! read. fspy then has no absolute path to report, but the program's calls
//! must go through as they do untraced.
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

use test_log::test;

/// Without read permission, a directory can be entered and its files used by
/// name, but on macOS its path can't be read.
#[test(tokio::test)]
async fn unreadable_cwd() -> anyhow::Result<()> {
    let tmp_dir = tempfile::tempdir()?;
    let dir = tmp_dir.path().join("dir");
    fs::create_dir(&dir)?;
    // This test binary, which lists its tests and exits successfully.
    fs::copy(std::env::current_exe()?, dir.join("tool"))?;
    fs::write(dir.join("script"), "#!./tool --list\n")?;
    fs::set_permissions(dir.join("script"), Permissions::from_mode(0o755))?;
    fs::set_permissions(&dir, Permissions::from_mode(0o311))?;

    let result = track_fn!(dir.to_str().unwrap().to_owned(), |dir: String| {
        set_current_dir(dir).unwrap();
        fs::metadata("script").unwrap();
        // Both the script and its interpreter are relative.
        let output = std::process::Command::new("./script").output().unwrap();
        assert!(output.status.success(), "{output:?}");
    })
    .await;
    // Let the temporary directory be deleted.
    fs::set_permissions(&dir, Permissions::from_mode(0o755))?;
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
    })
    .await?;
    Ok(())
}
