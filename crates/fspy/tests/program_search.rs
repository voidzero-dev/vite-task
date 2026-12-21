//! Finding the program to spawn records every path the search looks at,
//! including the `PATH` entries that don't have it.

mod test_utils;

use std::{env::join_paths, path::Path};

use fspy::PathAccess;
use test_log::test;
use test_utils::{assert_contains, track};

/// Spawns `program` with `PATH` set to an empty folder followed by
/// `system_dir`, and returns the accesses and the empty folder.
async fn spawn_through_empty_path_entry(
    program: &str,
    args: &[&str],
    system_dir: &Path,
    configure: impl FnOnce(&mut fspy::Command),
) -> anyhow::Result<(fspy::PathAccessIterable, tempfile::TempDir)> {
    let empty = tempfile::tempdir()?;
    let mut command = fspy::Command::new(program);
    command
        .args(args)
        .envs(std::env::vars_os())
        .env("PATH", join_paths([empty.path(), system_dir])?);
    configure(&mut command);
    Ok((track(command).await?, empty))
}

#[cfg(unix)]
#[test(tokio::test)]
async fn missing_path_candidates_are_recorded() -> anyhow::Result<()> {
    let (accesses, empty) =
        spawn_through_empty_path_entry("sh", &["-c", "exit 0"], Path::new("/bin"), |_| {}).await?;
    assert_contains(&accesses, &empty.path().join("sh"), PathAccess::Read);
    Ok(())
}

/// The extensions tried come from the command's `PATHEXT`, not this
/// process's.
#[cfg(windows)]
#[test(tokio::test)]
async fn missing_path_candidates_are_recorded() -> anyhow::Result<()> {
    let system_dir = Path::new(&std::env::var_os("SystemRoot").unwrap()).join("System32");
    let (accesses, empty) =
        spawn_through_empty_path_entry("cmd", &["/c", "exit 0"], &system_dir, |command| {
            command.env("PATHEXT", ".EXE");
        })
        .await?;
    assert_contains(&accesses, &empty.path().join("cmd"), PathAccess::Read);
    assert_contains(&accesses, &empty.path().join("cmd.EXE"), PathAccess::Read);
    test_utils::assert_not_contains(&accesses, &empty.path().join("cmd.COM"));
    assert_contains(&accesses, &system_dir.join("cmd.EXE"), PathAccess::Read);
    Ok(())
}
