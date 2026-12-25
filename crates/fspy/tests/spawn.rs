//! `Command::spawn` runs the program tracked through whatever process library
//! its closure spawns with.

mod test_utils;

use std::{io, path::PathBuf};

use fspy::{ChildProcess, PathAccess, error::SpawnError};
use test_utils::{assert_contains, command_for_fn};

/// A command that reads the file it is given, and that file.
fn reading_command() -> (fspy::Command, PathBuf, tempfile::TempDir) {
    let dir = tempfile::tempdir().unwrap();
    let file = dir.path().canonicalize().unwrap().join("input.txt");
    std::fs::write(&file, "input").unwrap();
    let command = command_for_fn!(file.to_str().unwrap().to_owned(), |file: String| {
        std::fs::read(file).unwrap();
    });
    (command.into(), file, dir)
}

/// A child of a process library fspy has no implementation for.
struct OtherChild(std::process::Child);

// SAFETY: the handle is that of the child process std spawned.
unsafe impl ChildProcess for OtherChild {
    #[cfg(windows)]
    fn process_handle(&self) -> std::os::windows::io::BorrowedHandle<'_> {
        std::os::windows::io::AsHandle::as_handle(&self.0)
    }
}

#[test_log::test]
fn tracks_a_child_type_implemented_outside_fspy() -> anyhow::Result<()> {
    let (command, file, _dir) = reading_command();
    let (OtherChild(mut child), tracker) = command.spawn(|mut cmd| cmd.spawn().map(OtherChild))?;
    assert!(child.wait()?.success());
    assert_contains(&tracker.finish()?, &file, PathAccess::Read);
    Ok(())
}

#[cfg(feature = "tokio")]
#[test_log::test(tokio::test)]
async fn tracks_a_tokio_child() -> anyhow::Result<()> {
    let (command, file, _dir) = reading_command();
    let (mut child, tracker) =
        command.spawn(|cmd| tokio::process::Command::from(cmd).kill_on_drop(true).spawn())?;
    assert!(child.wait().await?.success());
    assert_contains(&tracker.finish()?, &file, PathAccess::Read);
    Ok(())
}

#[test_log::test]
fn returns_the_error_of_the_closure() {
    let (command, ..) = reading_command();
    let result =
        command.spawn(|_| Err::<std::process::Child, _>(io::ErrorKind::ConnectionRefused.into()));
    let Err(SpawnError::OsSpawn(error)) = result else {
        panic!("expected the closure's error");
    };
    assert_eq!(error.kind(), io::ErrorKind::ConnectionRefused);
}

#[test_log::test]
fn invalid_working_directory_is_spawn_error() {
    let (mut command, _, dir) = reading_command();
    command.current_dir(dir.path().join("missing"));
    let result = command.spawn(|mut cmd| cmd.spawn());
    assert!(matches!(result, Err(SpawnError::OsSpawn(_))));
}
