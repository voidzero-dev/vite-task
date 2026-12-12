//! A child that shares its parent's memory, as `vfork` and `posix_spawn`
//! create, execs from the tracker's `SIGSYS` handler, which runs on a stack
//! of its own and builds the launcher's arguments in scratch memory. The
//! parent must not keep them once the child no longer needs them.
#![cfg(target_os = "linux")]

mod test_utils;

use std::{
    ffi::{CStr, CString},
    fs,
    io::{BufRead as _, BufReader},
    process::{Command, Stdio},
    ptr::{null, null_mut},
};

use test_log::test;

fn mappings() -> usize {
    std::fs::read_to_string("/proc/self/maps").unwrap().lines().count()
}

/// Returns how many bytes this process maps.
fn mapped_size() -> usize {
    let status = fs::read_to_string("/proc/self/status").unwrap();
    let size = status.lines().find_map(|line| line.strip_prefix("VmSize:")).unwrap();
    size.trim().strip_suffix(" kB").unwrap().parse::<usize>().unwrap() << 10
}

/// Runs `/bin/true` with `env` through `posix_spawn` and waits for it.
/// Returns the error `posix_spawn` reports.
fn spawn_true(env: &CString) -> i32 {
    spawn(c"/bin/true", &[c"true"], &[env.as_c_str()])
}

/// Runs `path` with `args` and `env` through `posix_spawn` and waits for it.
/// Returns the error `posix_spawn` reports.
fn spawn(path: &CStr, args: &[&CStr], env: &[&CStr]) -> i32 {
    let pointers = |strings: &[&CStr]| {
        strings.iter().map(|string| string.as_ptr().cast_mut()).chain([null_mut()]).collect()
    };
    let (arg_pointers, env_pointers): (Vec<_>, Vec<_>) = (pointers(args), pointers(env));
    let mut pid = 0;
    // SAFETY: the path is a C string, and the pointers are NULL-terminated
    // arrays of C strings.
    let error = unsafe {
        libc::posix_spawn(
            &raw mut pid,
            path.as_ptr(),
            null(),
            null(),
            arg_pointers.as_ptr(),
            env_pointers.as_ptr(),
        )
    };
    if error == 0 {
        let mut status = 0;
        // SAFETY: `pid` is a child of this process.
        assert_eq!(unsafe { libc::waitpid(pid, &raw mut status, 0) }, pid);
        assert_eq!(status, 0);
    }
    error
}

/// Spawns whose exec succeeds or fails leave the parent's mappings about as
/// they were.
#[test(tokio::test)]
async fn spawns_leave_no_mappings_behind() -> anyhow::Result<()> {
    track_fn!((), |(): ()| {
        let big = CString::new(format!("BIG={}", "x".repeat(100 << 10))).unwrap();
        // Longer than the kernel takes for one string, so the exec fails with
        // `E2BIG` after the handler built the launcher's arguments.
        let huge = CString::new(format!("HUGE={}", "x".repeat(3 << 20))).unwrap();
        assert_eq!(spawn_true(&big), 0);
        let before = mappings();
        for _ in 0..50 {
            assert_eq!(spawn_true(&huge), libc::E2BIG);
        }
        for _ in 0..200 {
            assert_eq!(spawn_true(&big), 0);
        }
        let grown = mappings().saturating_sub(before);
        assert!(grown < 20, "{grown} more mappings after 250 spawns");
    })
    .await?;
    Ok(())
}

/// Spawns through another tracked process's `exe` link leave the parent's
/// memory about as it was.
#[test(tokio::test)]
async fn spawns_through_exe_links_leave_no_memory_behind() -> anyhow::Result<()> {
    track_fn!((), |(): ()| {
        let mut other = Command::new("/bin/sh")
            .args(["-c", "echo ready; read line; true"])
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .spawn()
            .unwrap();
        // Once it runs, its link names its program.
        BufReader::new(other.stdout.take().unwrap()).read_line(&mut String::new()).unwrap();
        let exe = CString::new(format!("/proc/{}/exe", other.id())).unwrap();
        let spawn_exe = || spawn(&exe, &[c"sh", c"-c", c"true"], &[]);
        assert_eq!(spawn_exe(), 0);
        let before = mapped_size();
        for _ in 0..200 {
            assert_eq!(spawn_exe(), 0);
        }
        let grown = mapped_size().saturating_sub(before);
        assert!(grown < 1 << 20, "{grown} more bytes mapped after 200 spawns");
        drop(other.stdin.take());
        assert!(other.wait().unwrap().success());
    })
    .await?;
    Ok(())
}
