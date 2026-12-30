//! The system's own command line tools are tracked. On macOS, which doesn't
//! load the preload library into them, fspy runs its own builds instead.
#![cfg(unix)]
mod test_utils;

use std::{fs, path::Path, process::Stdio};

use fspy::{PathAccess, PathAccessIterable};
use test_log::test;
use test_utils::{assert_contains, assert_includes, track};

/// Runs `script` in `dir` with the system's tools.
async fn track_script(dir: &Path, script: &str) -> anyhow::Result<PathAccessIterable> {
    let mut command = fspy::Command::new("/bin/sh");
    command
        .args(["-c", script])
        .env("PATH", "/bin:/usr/bin")
        .current_dir(dir)
        .stdout(Stdio::null());
    track(command).await
}

#[test(tokio::test)]
async fn tools_that_walk_folders() -> anyhow::Result<()> {
    let tmp_dir = tempfile::tempdir()?;
    let dir = tmp_dir.path().canonicalize()?;
    fs::create_dir_all(dir.join("src/sub"))?;
    fs::write(dir.join("src/sub/file"), "text\n")?;

    for script in [
        "ls -R src",
        "find src -name file",
        "grep -r text src",
        "cp -R src dist",
        "tar cf src.tar src",
    ] {
        let accesses = track_script(&dir, script).await?;
        assert_includes(&accesses, &dir.join("src"), test_utils::read_dir);
        assert_includes(&accesses, &dir.join("src/sub"), test_utils::read_dir);
    }
    Ok(())
}

#[test(tokio::test)]
async fn tools_that_read_files() -> anyhow::Result<()> {
    let tmp_dir = tempfile::tempdir()?;
    let dir = tmp_dir.path().canonicalize()?;
    fs::write(dir.join("file"), "text\n")?;

    for script in [
        "cat file",
        "grep text file",
        "sed -n p file",
        "awk 1 file",
        // Programs that these tools run are tracked too.
        "echo file | xargs cat",
        "find . -name file -exec cat {} +",
    ] {
        let accesses = track_script(&dir, script).await?;
        assert_contains(&accesses, &dir.join("file"), PathAccess::Read);
    }
    Ok(())
}

#[test(tokio::test)]
async fn cp_writes_its_destination() -> anyhow::Result<()> {
    let tmp_dir = tempfile::tempdir()?;
    let dir = tmp_dir.path().canonicalize()?;
    fs::write(dir.join("file"), "text\n")?;

    let accesses = track_script(&dir, "cp file copy").await?;
    assert_contains(&accesses, &dir.join("file"), PathAccess::Read);
    assert_includes(&accesses, &dir.join("copy"), PathAccess::Write);
    Ok(())
}

#[test(tokio::test)]
async fn tar_reads_and_writes_files() -> anyhow::Result<()> {
    let tmp_dir = tempfile::tempdir()?;
    let dir = tmp_dir.path().canonicalize()?;
    fs::create_dir(dir.join("src"))?;
    fs::create_dir(dir.join("dist"))?;
    fs::write(dir.join("src/file"), "text\n")?;

    let accesses = track_script(&dir, "tar cf src.tar src").await?;
    assert_contains(&accesses, &dir.join("src/file"), PathAccess::Read);
    assert_includes(&accesses, &dir.join("src.tar"), PathAccess::Write);

    let accesses = track_script(&dir, "cd dist && tar xf ../src.tar").await?;
    assert_includes(&accesses, &dir.join("dist/src/file"), PathAccess::Write);
    Ok(())
}

/// Whether something was moved to `path`. `zip` and `rsync` write a temporary
/// file with a random name first.
#[cfg(target_os = "macos")]
fn is_move_target(accesses: &PathAccessIterable, path: &Path) -> bool {
    accesses
        .iter()
        .any(|access| matches!(access, PathAccess::Move { target, .. } if target.to_path() == path))
}

/// Only macOS is sure to have these tools.
#[cfg(target_os = "macos")]
#[test(tokio::test)]
async fn zip_unzip_and_rsync_read_and_write_files() -> anyhow::Result<()> {
    let tmp_dir = tempfile::tempdir()?;
    let dir = tmp_dir.path().canonicalize()?;
    fs::create_dir(dir.join("src"))?;
    fs::write(dir.join("src/file"), "text\n")?;

    let accesses = track_script(&dir, "zip -r src.zip src").await?;
    assert_includes(&accesses, &dir.join("src"), test_utils::read_dir);
    assert_contains(&accesses, &dir.join("src/file"), PathAccess::Read);
    assert!(is_move_target(&accesses, &dir.join("src.zip")));

    let accesses = track_script(&dir, "unzip src.zip -d unzipped").await?;
    assert_includes(&accesses, &dir.join("src.zip"), PathAccess::Read);
    assert_includes(&accesses, &dir.join("unzipped/src/file"), PathAccess::ReadWrite);

    let accesses = track_script(&dir, "rsync -a src/ synced").await?;
    assert_includes(&accesses, &dir.join("src"), test_utils::read_dir);
    assert_contains(&accesses, &dir.join("src/file"), PathAccess::Read);
    assert!(is_move_target(&accesses, &dir.join("synced/file")));
    Ok(())
}

/// macOS keeps some of its tools in `/sbin`.
#[cfg(target_os = "macos")]
#[test(tokio::test)]
async fn sbin_tools_read_files() -> anyhow::Result<()> {
    let tmp_dir = tempfile::tempdir()?;
    let dir = tmp_dir.path().canonicalize()?;
    fs::write(dir.join("file"), "text\n")?;

    for script in ["/sbin/md5sum file", "/sbin/sha256sum file"] {
        let accesses = track_script(&dir, script).await?;
        assert_contains(&accesses, &dir.join("file"), PathAccess::Read);
    }
    Ok(())
}
