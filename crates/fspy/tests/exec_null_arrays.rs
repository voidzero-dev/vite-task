//! macOS and Linux run an exec with a NULL `argv` or `envp` as one with an
//! empty array. Under fspy, it must run the same way, and stay tracked.
//!
//! Windows has no such calls.
#![cfg(unix)]

mod test_utils;

use std::{
    ffi::{CStr, CString},
    os::unix::fs::PermissionsExt as _,
    ptr::null,
};

use fspy::PathAccess;
use libc::{c_char, c_int};
use test_log::test;
use test_utils::assert_contains;

type Array = *const *const c_char;

fn wait_for_exit_code(pid: libc::pid_t) -> c_int {
    let mut status = 0;
    // SAFETY: `pid` is a child of this process, and `status` is writable.
    assert_eq!(unsafe { libc::waitpid(pid, &raw mut status, 0) }, pid);
    assert!(libc::WIFEXITED(status), "wait status {status:#x}");
    libc::WEXITSTATUS(status)
}

fn fork_and_execve(program: &CStr, argv: Array, envp: Array) -> c_int {
    // SAFETY: the child only calls `execve` and `_exit`.
    let pid = unsafe { libc::fork() };
    if pid == 0 {
        // SAFETY: `argv` and `envp` are NULL or NULL-terminated arrays.
        unsafe {
            libc::execve(program.as_ptr(), argv, envp);
            libc::_exit(1);
        }
    }
    assert!(pid > 0);
    wait_for_exit_code(pid)
}

fn posix_spawn(program: &CStr, argv: Array, envp: Array) -> c_int {
    let mut pid = 0;
    // SAFETY: `argv` and `envp` are NULL or NULL-terminated arrays.
    let error = unsafe {
        libc::posix_spawn(&raw mut pid, program.as_ptr(), null(), null(), argv.cast(), envp.cast())
    };
    assert_eq!(error, 0);
    wait_for_exit_code(pid)
}

/// Runs `script` with a NULL `argv` or `envp` or both, by `posix_spawn` or
/// `execve`, and returns its exit code.
fn exec_with_null_arrays(script: &str, spawn: bool, null_argv: bool, null_envp: bool) -> c_int {
    let script = CString::new(script).unwrap();
    let argv = [script.as_ptr(), c"argument".as_ptr(), null()];
    let envp = [c"NAME=value".as_ptr(), null()];
    let argv = if null_argv { null() } else { argv.as_ptr() };
    let envp = if null_envp { null() } else { envp.as_ptr() };
    if spawn { posix_spawn(&script, argv, envp) } else { fork_and_execve(&script, argv, envp) }
}

#[test(tokio::test)]
async fn null_arrays_are_empty() -> anyhow::Result<()> {
    let tmp_dir = tempfile::tempdir()?;
    let dir = tmp_dir.path().canonicalize()?;
    let input = dir.join("input");
    std::fs::write(&input, "")?;
    let script = dir.join("script");
    // The scripts would see this value if they inherited the environment.
    // SAFETY: this is the only test in this process, so no other thread uses
    // the environment.
    unsafe { std::env::set_var("NAME", "inherited") };

    for (null_argv, null_envp) in [(false, true), (true, false), (true, true)] {
        // A script, since its interpreter gets arguments even without `argv`.
        let expected = format!(
            "{} {}",
            if null_argv { "0" } else { "1" },
            if null_envp { "unset" } else { "value" }
        );
        std::fs::write(
            &script,
            format!(
                "#!/bin/sh\n: < '{}'\n[ \"$# ${{NAME-unset}}\" = '{expected}' ] && exit 42\n",
                input.display()
            ),
        )?;
        std::fs::set_permissions(&script, std::fs::Permissions::from_mode(0o755))?;

        for spawn in [false, true] {
            // glibc's `posix_spawn` itself reads through a NULL `argv`.
            if spawn && null_argv && !cfg!(target_os = "macos") {
                continue;
            }
            let script = script.to_str().unwrap().to_owned();
            assert_eq!(exec_with_null_arrays(&script, spawn, null_argv, null_envp), 42);
            let args = (script, spawn, null_argv, null_envp);
            let accesses = track_fn!(args, |(script, spawn, null_argv, null_envp): (
                String,
                bool,
                bool,
                bool
            )| {
                assert_eq!(exec_with_null_arrays(&script, spawn, null_argv, null_envp), 42);
            })
            .await?;
            // Only the script reads it, so the script was tracked.
            assert_contains(&accesses, &input, PathAccess::Read);
        }
    }
    Ok(())
}
