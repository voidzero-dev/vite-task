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

/// Runs `script`, which exits with 42, with a NULL `argv` or `envp` or both.
fn exec_with_null_arrays(script: &str, null_argv: bool, null_envp: bool) {
    let script = CString::new(script).unwrap();
    let argv = [script.as_ptr(), null()];
    let envp = [c"NAME=value".as_ptr(), null()];
    let argv = if null_argv { null() } else { argv.as_ptr() };
    let envp = if null_envp { null() } else { envp.as_ptr() };

    assert_eq!(fork_and_execve(&script, argv, envp), 42);
    // glibc's `posix_spawn` itself reads through a NULL `argv`.
    if cfg!(target_os = "macos") || !null_argv {
        assert_eq!(posix_spawn(&script, argv, envp), 42);
    }
}

#[test(tokio::test)]
async fn null_arrays_are_empty() -> anyhow::Result<()> {
    let tmp_dir = tempfile::tempdir()?;
    let dir = tmp_dir.path().canonicalize()?;
    let input = dir.join("input");
    std::fs::write(&input, "")?;
    // A script, since its interpreter gets arguments even without `argv`.
    let script = dir.join("script");
    std::fs::write(&script, format!("#!/bin/sh\n: < '{}'\nexit 42\n", input.display()))?;
    std::fs::set_permissions(&script, std::fs::Permissions::from_mode(0o755))?;
    let script = script.to_str().unwrap().to_owned();

    for (null_argv, null_envp) in [(false, true), (true, false), (true, true)] {
        exec_with_null_arrays(&script, null_argv, null_envp);
        let args = (script.clone(), null_argv, null_envp);
        let accesses = track_fn!(args, |(script, null_argv, null_envp): (String, bool, bool)| {
            exec_with_null_arrays(&script, null_argv, null_envp);
        })
        .await?;
        // Only the script reads it, so the script was tracked.
        assert_contains(&accesses, &input, PathAccess::Read);
    }
    Ok(())
}
