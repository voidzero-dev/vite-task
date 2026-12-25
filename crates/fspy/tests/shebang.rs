#![cfg(unix)]
mod test_utils;

use std::{
    os::unix::fs::PermissionsExt,
    path::Path,
    process::{Command, Stdio},
};

use fspy::{PathAccess, error::SpawnError};
use test_log::test;
use test_utils::{assert_contains, assert_includes, track};
use tokio::fs;

#[test(tokio::test)]
async fn spawn_sh_shebang() -> anyhow::Result<()> {
    let tmp_dir = tempfile::TempDir::new()?;

    let shebang_script_path = tmp_dir.path().join("fspy_test_shebang_script.sh");
    let shebang_script_path = shebang_script_path.into_os_string().into_string().unwrap();

    fs::write(&shebang_script_path, "#!/bin/sh\ncat hello\n").await?;

    let mut perms = fs::metadata(&shebang_script_path).await?.permissions();
    perms.set_mode(0o755);
    fs::set_permissions(&shebang_script_path, perms).await?;

    let accesses = track_fn!(shebang_script_path.clone(), |shebang_script_path: String| {
        let _ignored = Command::new(&shebang_script_path)
            .current_dir("/")
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .status()
            .expect("Failed to execute shebang script");
    })
    .await?;

    assert_contains(&accesses, Path::new(&shebang_script_path), PathAccess::Read);
    assert_contains(&accesses, Path::new("/hello"), PathAccess::Read);

    Ok(())
}

/// fspy resolves the program it spawns itself, so it records what that reads,
/// as it does for the execs it traces.
#[test(tokio::test)]
async fn spawn_root_shebang_script() -> anyhow::Result<()> {
    let tmp_dir = tempfile::TempDir::new()?;
    let script_path = tmp_dir.path().join("root_shebang.sh");
    fs::write(&script_path, "#!/bin/sh\necho ok\n").await?;
    fs::set_permissions(&script_path, std::fs::Permissions::from_mode(0o755)).await?;

    let mut command = fspy::Command::new(&script_path);
    command.stdout(Stdio::null());
    let accesses = track(command).await?;

    assert_contains(&accesses, &script_path, PathAccess::Read);
    assert_includes(&accesses, Path::new("/bin/sh"), PathAccess::Read);

    Ok(())
}

#[test(tokio::test)]
async fn spawn_shebang_with_long_interpreter_path() -> anyhow::Result<()> {
    let tmp_dir = tempfile::TempDir::new()?;

    // Kernels read 256 (Linux) or 512 (macOS) bytes of the shebang line, so a
    // 200-byte interpreter path must be kept whole. It ends in `sh`: BusyBox,
    // Alpine's `/bin/sh`, picks the applet to run by that name.
    let mut interpreter = tmp_dir.path().to_path_buf();
    while interpreter.as_os_str().len() < 150 {
        interpreter.push("d".repeat(40));
    }
    interpreter.push("x".repeat(200 - interpreter.as_os_str().len() - "//sh".len()));
    fs::create_dir_all(&interpreter).await?;
    interpreter.push("sh");
    assert_eq!(interpreter.as_os_str().len(), 200);
    fs::symlink("/bin/sh", &interpreter).await?;

    let script_path = tmp_dir.path().join("long_shebang.sh");
    fs::write(&script_path, format!("#!{}\necho ok\n", interpreter.display())).await?;
    fs::set_permissions(&script_path, std::fs::Permissions::from_mode(0o755)).await?;
    let script_path = script_path.into_os_string().into_string().unwrap();

    let accesses = track_fn!(script_path, |script_path: String| {
        let output = Command::new(&script_path).stdin(Stdio::null()).output();
        // On macOS, fspy only swaps the arm64e `/bin/sh` for its own shell when
        // it's run by that path. Through the symlink, dyld refuses to load the
        // arm64 preload into it where SIP is off (as on CI runners), so only
        // check there that the whole interpreter path was read.
        if cfg!(target_os = "linux") {
            let output = output.expect("Failed to execute shebang script");
            assert_eq!(
                output.stdout,
                b"ok\n",
                "stderr: {}",
                String::from_utf8_lossy(&output.stderr)
            );
        }
    })
    .await?;

    assert_contains(&accesses, &interpreter, PathAccess::Read);

    Ok(())
}

/// A relative `#!` interpreter resolves in the directory the program runs
/// in, as under the kernel, and is recorded by its absolute path.
#[test(tokio::test)]
async fn spawn_root_shebang_with_relative_interpreter() -> anyhow::Result<()> {
    let tmp_dir = tempfile::TempDir::new()?;
    let dir = tmp_dir.path().join("sub");
    fs::create_dir(&dir).await?;
    // Run it through a symlink: paths are reported under the directory's
    // real path, as `getcwd` names it.
    let link = tmp_dir.path().join("link");
    fs::symlink(&dir, &link).await?;
    let dir = dir.canonicalize()?;
    // This test binary, which lists its tests and exits successfully.
    fs::copy(std::env::current_exe()?, dir.join("interpreter")).await?;
    let script_path = dir.join("script");
    fs::write(&script_path, "#!./interpreter --list\n").await?;
    fs::set_permissions(&script_path, std::fs::Permissions::from_mode(0o755)).await?;

    let mut command = fspy::Command::new(&script_path);
    command.current_dir(&link).stdout(Stdio::null());
    let accesses = track(command).await?;

    assert_contains(&accesses, &script_path, PathAccess::Read);
    assert_contains(&accesses, &dir.join("interpreter"), PathAccess::Read);

    Ok(())
}

/// The same for a program that a tracked process spawns in another directory.
#[test(tokio::test)]
async fn spawn_shebang_with_relative_interpreter_in_another_directory() -> anyhow::Result<()> {
    let tmp_dir = tempfile::TempDir::new()?;
    let dir = tmp_dir.path().canonicalize()?;
    // This test binary, which lists its tests and exits successfully.
    fs::copy(std::env::current_exe()?, dir.join("interpreter")).await?;
    let script_path = dir.join("script");
    fs::write(&script_path, "#!./interpreter --list\n").await?;
    fs::set_permissions(&script_path, std::fs::Permissions::from_mode(0o755)).await?;

    let accesses = track_fn!(dir.to_str().unwrap().to_owned(), |dir: String| {
        let script_path = Path::new(&dir).join("script");
        let output = Command::new(script_path).current_dir(dir).output().unwrap();
        assert!(output.status.success(), "{output:?}");
    })
    .await?;

    assert_contains(&accesses, &script_path, PathAccess::Read);
    assert_contains(&accesses, &dir.join("interpreter"), PathAccess::Read);

    Ok(())
}

/// macOS can't track the system's own shell, so fspy runs its own instead, by
/// whichever path the `#!` line names it.
#[test(tokio::test)]
async fn spawn_root_shebang_with_relative_system_shell() -> anyhow::Result<()> {
    let tmp_dir = tempfile::TempDir::new()?;
    let input = tmp_dir.path().canonicalize()?.join("input");
    fs::write(&input, "").await?;
    let script_path = tmp_dir.path().join("script");
    fs::write(&script_path, format!("#!./bin/sh\n: < '{}'\n", input.display())).await?;
    fs::set_permissions(&script_path, std::fs::Permissions::from_mode(0o755)).await?;

    let mut command = fspy::Command::new(&script_path);
    command.current_dir("/");
    let accesses = track(command).await?;

    assert_contains(&accesses, &input, PathAccess::Read);

    Ok(())
}

/// A program whose exec fails fails the spawn with the exec's error.
#[test(tokio::test)]
async fn spawn_root_shebang_with_missing_interpreter() -> anyhow::Result<()> {
    let tmp_dir = tempfile::TempDir::new()?;
    let script_path = tmp_dir.path().join("script");
    fs::write(&script_path, "#!./missing\n").await?;
    fs::set_permissions(&script_path, std::fs::Permissions::from_mode(0o755)).await?;

    let mut command = fspy::Command::new(&script_path);
    command.current_dir(tmp_dir.path());
    let error = match command.spawn(|mut cmd| cmd.spawn()) {
        Err(SpawnError::OsSpawn(error)) => error,
        Err(error) => panic!("expected an OS spawn error, got {error:?}"),
        Ok(_) => panic!("expected an OS spawn error, got a child"),
    };
    assert_eq!(error.raw_os_error(), Some(libc::ENOENT));
    Ok(())
}
