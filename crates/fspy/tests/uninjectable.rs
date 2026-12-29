//! macOS doesn't load fspy's preload library into every program. One that
//! can't be tracked fails to start, and the run stays complete.
#![cfg(target_os = "macos")]
mod test_utils;

use std::{
    fs::{self, File},
    io,
    os::unix::{fs::PermissionsExt as _, process::CommandExt as _},
    path::{Path, PathBuf},
    process::Command,
};

use fspy::{PathAccess, PathAccessIterable, error::SpawnError};
use test_log::test;
use test_utils::{assert_contains, command_for_fn, track};

const ALLOW_DYLD_VARIABLES: &str = "com.apple.security.cs.allow-dyld-environment-variables";
const DISABLE_LIBRARY_VALIDATION: &str = "com.apple.security.cs.disable-library-validation";

/// Copies this test binary into `dir` and signs it with `options`, as
/// `codesign --options` takes them, and `entitlements`.
fn signed_copy(dir: &Path, options: &str, entitlements: &[&str]) -> anyhow::Result<PathBuf> {
    let program = dir.join("program");
    fs::copy(std::env::current_exe()?, &program)?;
    let entries = entitlements
        .iter()
        .map(|name| format!("<key>{name}</key><true/>"))
        .collect::<Vec<_>>()
        .concat();
    let plist = dir.join("entitlements.plist");
    fs::write(&plist, format!("<plist version=\"1.0\"><dict>{entries}</dict></plist>"))?;
    let output = Command::new("codesign")
        .args(["--force", "--sign", "-", "--options", options, "--entitlements"])
        .args([&plist, &program])
        .output()?;
    assert!(output.status.success(), "{}", String::from_utf8_lossy(&output.stderr));
    Ok(program)
}

/// Whether a copy of this test binary signed with `options` and
/// `entitlements` starts under fspy, in which case its accesses must be
/// recorded.
async fn runs_tracked(options: &str, entitlements: &[&str]) -> anyhow::Result<bool> {
    let dir = tempfile::tempdir()?;
    let input = dir.path().join("input");
    let mut command = command_for_fn!(input.to_str().unwrap().to_owned(), |input: String| {
        let _ = File::open(input);
    });
    let program = signed_copy(dir.path(), options, entitlements)?;
    command.program = program.clone().into();
    match fspy::Command::from(command).spawn() {
        Ok((mut child, tracker)) => {
            assert!(child.wait().await?.success());
            assert_contains(&tracker.finish()?, &input, PathAccess::Read);
            Ok(true)
        }
        Err(SpawnError::NotInjectable { program: refused }) => {
            assert_eq!(refused, program);
            Ok(false)
        }
        Err(error) => Err(error.into()),
    }
}

#[test(tokio::test)]
async fn signatures() -> anyhow::Result<()> {
    let both = &[ALLOW_DYLD_VARIABLES, DISABLE_LIBRARY_VALIDATION][..];
    for (options, entitlements, expected) in [
        ("kill", &[][..], true),
        // Like the official builds of Node.js.
        ("runtime", both, true),
        ("runtime", &[], false),
        ("runtime", &[ALLOW_DYLD_VARIABLES], false),
        ("runtime", &[DISABLE_LIBRARY_VALIDATION], false),
        ("library", both, false),
        ("restrict", both, false),
    ] {
        assert_eq!(
            runs_tracked(options, entitlements).await?,
            expected,
            "{options} {entitlements:?}"
        );
    }
    Ok(())
}

#[test(tokio::test)]
async fn root_program() -> anyhow::Result<()> {
    let dir = tempfile::tempdir()?;
    let script = dir.path().join("script");
    fs::write(&script, "#!/bin/zsh\n")?;
    fs::set_permissions(&script, fs::Permissions::from_mode(0o755))?;

    for program in [Path::new("/bin/zsh"), &script] {
        let error = fspy::Command::new(program).spawn().err().expect("zsh can't be tracked");
        assert_eq!(
            error.to_string(),
            "cannot track `/bin/zsh`: macOS does not load injected libraries into it"
        );
    }
    Ok(())
}

/// The process that starts the program gets an error, and what it does then is
/// tracked.
#[test(tokio::test)]
async fn child_program() -> anyhow::Result<()> {
    let dir = tempfile::tempdir()?;
    let dir = dir.path().canonicalize()?;
    let accesses = track_fn!(dir.to_str().unwrap().to_owned(), |dir: String| {
        let zsh = || {
            let mut command = Command::new("/bin/zsh");
            command.args(["-c", ": > ran"]).current_dir(&dir);
            command
        };
        // `posix_spawn`, then `execvp`.
        let spawn_error = zsh().spawn().expect_err("zsh can't be tracked");
        for error in [spawn_error, zsh().exec()] {
            assert_eq!(error.kind(), io::ErrorKind::PermissionDenied);
        }
        assert!(!Path::new(&dir).join("ran").exists());
        let _ = File::open(Path::new(&dir).join("fallback"));
    })
    .await?;
    assert_contains(&accesses, Path::new("/bin/zsh"), PathAccess::Read);
    assert_contains(&accesses, &dir.join("fallback"), PathAccess::Read);
    assert_eq!(blocked_programs(&accesses), [Path::new("/bin/zsh"); 2]);
    Ok(())
}

/// Every program whose exec was blocked, as recorded.
fn blocked_programs(accesses: &PathAccessIterable) -> Vec<PathBuf> {
    accesses
        .iter()
        .filter_map(|access| match access {
            PathAccess::BlockedExec(program) => Some(program.to_path().to_path_buf()),
            _ => None,
        })
        .collect()
}

/// The record names the program that would have run, by its absolute path.
#[test(tokio::test)]
async fn blocked_program_path() -> anyhow::Result<()> {
    let dir = tempfile::tempdir()?;
    let dir = dir.path().canonicalize()?;
    let script = dir.join("script");
    fs::write(&script, "#!/bin/zsh\n")?;
    fs::set_permissions(&script, fs::Permissions::from_mode(0o755))?;
    let program = signed_copy(&dir, "runtime", &[])?;

    let accesses = track_fn!(dir.to_str().unwrap().to_owned(), |dir: String| {
        for program in ["./script", "./program"] {
            // `posix_spawn` with a directory to start in, then `execvp`.
            let spawned = Command::new(program).current_dir(&dir).spawn();
            std::env::set_current_dir(&dir).unwrap();
            for error in [spawned.expect_err("it can't be tracked"), Command::new(program).exec()] {
                assert_eq!(error.kind(), io::ErrorKind::PermissionDenied);
            }
        }
        // It fails by itself.
        Command::new("/nonexistent").spawn().unwrap_err();
    })
    .await?;
    let zsh = PathBuf::from("/bin/zsh");
    assert_eq!(blocked_programs(&accesses), [zsh.clone(), zsh, program.clone(), program]);
    Ok(())
}

#[test(tokio::test)]
async fn shell_command() -> anyhow::Result<()> {
    let dir = tempfile::tempdir()?;
    let dir = dir.path().canonicalize()?;
    fs::write(dir.join("fallback"), "")?;
    let mut command = fspy::Command::new("/bin/sh");
    command
        .args(["-c", "zsh -c : 2>/dev/null; [ $? = 126 ] && cat fallback"])
        .env("PATH", "/bin:/usr/bin")
        .current_dir(&dir);
    let accesses = track(command).await?;
    assert_contains(&accesses, &dir.join("fallback"), PathAccess::Read);
    Ok(())
}
