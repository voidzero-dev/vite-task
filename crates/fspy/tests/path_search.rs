//! A `PATH` search moves on to the next entry when the exec of a candidate
//! fails with an errno that libc's search moves on after, as it does
//! untraced. Each case puts such a candidate first on `PATH` and a script
//! that exits with 42 after it.
//!
//! On macOS the preload searches `PATH` itself; on Linux libc searches it,
//! moving on based on the errno fspy returns for each candidate's `execve`.
//! std spawns a program without `/` with `posix_spawnp`, or with `execvp`
//! in a forked child when the command sets `PATH`, so each case runs both.
#![cfg(unix)]

mod test_utils;

use std::{
    os::unix::fs::PermissionsExt as _,
    path::{Path, PathBuf},
    process::Command,
};

use fspy::PathAccess;
use test_log::test;
use test_utils::assert_includes;

/// Creates `<dir>/first` and `<dir>/second`, the second holding a `tool`
/// script that exits with 42, and returns them with the `PATH` searching
/// them in order.
fn path_dirs(dir: &Path) -> anyhow::Result<(PathBuf, String)> {
    let (first, second) = (dir.join("first"), dir.join("second"));
    std::fs::create_dir(&first)?;
    std::fs::create_dir(&second)?;
    let tool = second.join("tool");
    std::fs::write(&tool, "#!/bin/sh\nexit 42\n")?;
    std::fs::set_permissions(&tool, std::fs::Permissions::from_mode(0o755))?;
    let path = format!("{}:{}:/usr/bin:/bin", first.display(), second.display());
    Ok((first, path))
}

/// Runs `tool` untraced and traced, with `PATH` set both on the process
/// that spawns it (`posix_spawnp`) and on the command (`execvp`), and
/// returns the traced run's accesses.
async fn spawn_tool(path: String) -> anyhow::Result<fspy::PathAccessIterable> {
    let mut command = test_utils::command_for_fn!(path.clone(), |path: String| {
        let code = |status: std::io::Result<std::process::ExitStatus>| {
            status.map(|status| status.code()).map_err(|error| error.raw_os_error())
        };
        let posix_spawnp = code(Command::new("tool").status());
        let execvp = code(Command::new("tool").env("PATH", path).status());
        assert_eq!((posix_spawnp, execvp), (Ok(Some(42)), Ok(Some(42))));
    });
    command.envs.insert("PATH".into(), path.into());
    assert!(Command::from(command.clone()).status()?.success(), "the untraced run failed");
    test_utils::track(fspy::Command::from(command)).await
}

/// Puts a script whose `#!` line names `interpreter` first on `PATH`, and
/// asserts that the traced search reads both.
async fn moves_on_after_script(dir: &Path, interpreter: &Path) -> anyhow::Result<()> {
    let (first, path) = path_dirs(dir)?;
    let tool = first.join("tool");
    std::fs::write(&tool, format!("#!{}\n", interpreter.display()))?;
    std::fs::set_permissions(&tool, std::fs::Permissions::from_mode(0o755))?;

    let accesses = spawn_tool(path).await?;
    assert_includes(&accesses, &tool, PathAccess::Read);
    assert_includes(&accesses, interpreter, PathAccess::Read);
    Ok(())
}

/// Exec fails with `ENOENT`.
#[test(tokio::test)]
async fn moves_on_after_a_missing_interpreter() -> anyhow::Result<()> {
    let dir = tempfile::tempdir()?;
    moves_on_after_script(dir.path(), &dir.path().join("missing-interpreter")).await
}

/// Exec fails with `EACCES`.
#[test(tokio::test)]
async fn moves_on_after_a_non_executable_interpreter() -> anyhow::Result<()> {
    let dir = tempfile::tempdir()?;
    let interpreter = dir.path().join("non-executable-interpreter");
    std::fs::write(&interpreter, "")?;
    moves_on_after_script(dir.path(), &interpreter).await
}

/// Exec fails with `EACCES`.
#[test(tokio::test)]
async fn moves_on_after_a_directory() -> anyhow::Result<()> {
    let dir = tempfile::tempdir()?;
    let (first, path) = path_dirs(dir.path())?;
    let tool = first.join("tool");
    std::fs::create_dir(&tool)?;

    let accesses = spawn_tool(path).await?;
    assert_includes(&accesses, &tool, PathAccess::Read);
    Ok(())
}

/// Exec fails with `EACCES`, without waiting for a writer.
#[test(tokio::test)]
async fn moves_on_after_a_fifo() -> anyhow::Result<()> {
    let dir = tempfile::tempdir()?;
    let (first, path) = path_dirs(dir.path())?;
    let tool = first.join("tool");
    nix::unistd::mkfifo(&tool, nix::sys::stat::Mode::S_IRWXU)?;

    let accesses = spawn_tool(path).await?;
    assert_includes(&accesses, &tool, PathAccess::Read);
    Ok(())
}
