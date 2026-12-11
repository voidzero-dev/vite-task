//! A child that shares its parent's memory, as `vfork` and `posix_spawn`
//! create, execs from the tracker's `SIGSYS` handler, which runs on a stack
//! of its own and builds the launcher's arguments in scratch memory. The
//! parent must not keep them once the child no longer needs them.
#![cfg(target_os = "linux")]

mod test_utils;

use std::{
    ffi::CString,
    ptr::{null, null_mut},
};

use test_log::test;

fn mappings() -> usize {
    std::fs::read_to_string("/proc/self/maps").unwrap().lines().count()
}

/// Runs `/bin/true` with `env` through `posix_spawn` and waits for it.
/// Returns the error `posix_spawn` reports.
fn spawn_true(env: &CString) -> i32 {
    let argv = [c"true".as_ptr().cast_mut(), null_mut()];
    let envp = [env.as_ptr().cast_mut(), null_mut()];
    let mut pid = 0;
    // SAFETY: the path is a C string, and `argv` and `envp` are
    // NULL-terminated arrays of C strings.
    let error = unsafe {
        libc::posix_spawn(
            &raw mut pid,
            c"/bin/true".as_ptr(),
            null(),
            null(),
            argv.as_ptr(),
            envp.as_ptr(),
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
