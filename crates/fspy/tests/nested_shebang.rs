//! A `#!` interpreter that is itself a script runs, or fails, under fspy as
//! it does untraced: Linux follows up to five such interpreters and fails
//! with `ELOOP` after that, and macOS fails with `ENOEXEC`. An interpreter
//! that is a FIFO fails with `EACCES` without waiting for a writer.
#![cfg(unix)]

mod test_utils;

use std::{
    ffi::CString,
    os::unix::{ffi::OsStringExt as _, fs::PermissionsExt as _},
    path::{Path, PathBuf},
    ptr::null,
};

use fspy::PathAccess;
use libc::c_char;
use test_log::test;
use test_utils::assert_includes;

/// Writes `len` scripts into `dir`, each naming the next as its `#!`
/// interpreter and the last naming `/bin/sh` and exiting with 42, and
/// returns their paths.
fn script_chain(dir: &Path, len: usize) -> anyhow::Result<Vec<PathBuf>> {
    let scripts: Vec<PathBuf> = (0..len).map(|i| dir.join(format!("chain{len}-{i}"))).collect();
    for (i, script) in scripts.iter().enumerate() {
        let content = scripts.get(i + 1).map_or_else(
            || "#!/bin/sh\nexit 42\n".to_owned(),
            |next| format!("#!{}\n", next.display()),
        );
        std::fs::write(script, content)?;
        std::fs::set_permissions(script, std::fs::Permissions::from_mode(0o755))?;
    }
    Ok(scripts)
}

/// Spawns each program with `posix_spawn` and returns its exit code, or the
/// negated errno the spawn failed with. Unlike the `p` variants,
/// `posix_spawn` never retries a file that fails with `ENOEXEC` with
/// `/bin/sh`.
fn spawn_all(programs: &[String]) -> Vec<i32> {
    let env: Vec<CString> = std::env::vars_os()
        .map(|(name, value)| {
            let mut entry = name.into_vec();
            entry.push(b'=');
            entry.extend(value.into_vec());
            CString::new(entry).unwrap()
        })
        .collect();
    let mut envp: Vec<*const c_char> = env.iter().map(|entry| entry.as_ptr()).collect();
    envp.push(null());
    programs
        .iter()
        .map(|program| {
            let program = CString::new(program.as_str()).unwrap();
            let argv = [program.as_ptr(), null()];
            let mut pid = 0;
            // SAFETY: `program`, `argv` and `envp` are valid C strings and
            // NULL-terminated arrays of them.
            let ret = unsafe {
                libc::posix_spawn(
                    &raw mut pid,
                    program.as_ptr(),
                    null(),
                    null(),
                    argv.as_ptr().cast(),
                    envp.as_ptr().cast(),
                )
            };
            if ret != 0 {
                return -ret;
            }
            let mut status = 0;
            // SAFETY: `pid` is the child just spawned.
            assert_eq!(unsafe { libc::waitpid(pid, &raw mut status, 0) }, pid);
            libc::WEXITSTATUS(status)
        })
        .collect()
}

#[test(tokio::test)]
async fn nested_interpreters_run_like_untraced() -> anyhow::Result<()> {
    let dir = tempfile::tempdir()?;
    let mut chains = Vec::new();
    for len in [1, 2, 5, 6] {
        chains.push(script_chain(dir.path(), len)?);
    }
    let programs: Vec<String> =
        chains.iter().map(|chain| chain[0].to_str().unwrap().to_owned()).collect();

    let untraced = spawn_all(&programs);
    #[cfg(target_os = "linux")]
    assert_eq!(untraced, [42, 42, 42, -libc::ELOOP]);
    #[cfg(target_os = "macos")]
    assert_eq!(untraced, [42, -libc::ENOEXEC, -libc::ENOEXEC, -libc::ENOEXEC]);

    let arg = (programs, untraced);
    let accesses = track_fn!(arg, |(programs, untraced): (Vec<String>, Vec<i32>)| {
        assert_eq!(spawn_all(&programs), untraced);
    })
    .await?;
    // The nested interpreter is read whether it runs or fails.
    assert_includes(&accesses, &chains[1][1], PathAccess::Read);
    Ok(())
}

#[test(tokio::test)]
async fn fifo_interpreter_fails_without_blocking() -> anyhow::Result<()> {
    let dir = tempfile::tempdir()?;
    let fifo = dir.path().join("fifo");
    nix::unistd::mkfifo(&fifo, nix::sys::stat::Mode::S_IRWXU)?;
    let script = dir.path().join("script");
    std::fs::write(&script, format!("#!{}\n", fifo.display()))?;
    std::fs::set_permissions(&script, std::fs::Permissions::from_mode(0o755))?;
    let programs = vec![script.to_str().unwrap().to_owned()];

    assert_eq!(spawn_all(&programs), [-libc::EACCES]);

    let accesses = track_fn!(programs, |programs: Vec<String>| {
        assert_eq!(spawn_all(&programs), [-libc::EACCES]);
    })
    .await?;
    assert_includes(&accesses, &fifo, PathAccess::Read);
    Ok(())
}
