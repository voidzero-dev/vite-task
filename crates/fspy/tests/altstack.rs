//! A thread may unmap its alternate signal stack while it is still
//! registered, as Wasmtime does when a thread exits. The tracker's `SIGSYS`
//! frames, which the kernel writes to the alternate stack, must not land
//! there.
#![cfg(target_os = "linux")]

mod test_utils;

use std::{
    fs::File,
    mem::MaybeUninit,
    ptr::{null, null_mut},
};

use fspy::PathAccess;
use test_log::test;
use test_utils::assert_contains;

#[test(tokio::test)]
async fn trap_after_unmapping_alternate_stack() -> anyhow::Result<()> {
    let tmp_dir = tempfile::tempdir()?;
    let tmp_path = tmp_dir.path().join("hello");
    let tmp_path_str = tmp_path.to_str().unwrap().to_owned();
    let accesses = track_fn!(tmp_path_str, |tmp_path_str: String| {
        let size = 256 << 10;
        // SAFETY: the stack is a fresh anonymous mapping, and `old` is
        // written before it is read.
        unsafe {
            let stack = libc::mmap(
                null_mut(),
                size,
                libc::PROT_READ | libc::PROT_WRITE,
                libc::MAP_PRIVATE | libc::MAP_ANONYMOUS,
                -1,
                0,
            );
            assert_ne!(stack, libc::MAP_FAILED);
            let new = libc::stack_t { ss_sp: stack, ss_flags: 0, ss_size: size };
            assert_eq!(libc::sigaltstack(&raw const new, null_mut()), 0);
            let mut old = MaybeUninit::<libc::stack_t>::uninit();
            assert_eq!(libc::sigaltstack(null(), old.as_mut_ptr()), 0);
            assert_eq!(old.assume_init().ss_sp, stack);
            assert_eq!(libc::munmap(stack, size), 0);
        }
        let _ = File::open(tmp_path_str);
    })
    .await?;
    assert_contains(&accesses, &tmp_path, PathAccess::Read);
    Ok(())
}

/// A thread that never set an alternate stack reads back none, as untracked.
/// The tracked function runs on the initial thread before the Rust runtime,
/// which would set one, and exec leaves the initial thread's stack without
/// the `SS_DISABLE` flag.
#[test(tokio::test)]
async fn query_without_alternate_stack() -> anyhow::Result<()> {
    track_fn!((), |(): ()| {
        let mut old = MaybeUninit::<libc::stack_t>::uninit();
        // SAFETY: `old` is writable for a `stack_t`, which the call writes.
        let old = unsafe {
            assert_eq!(libc::sigaltstack(null(), old.as_mut_ptr()), 0);
            old.assume_init()
        };
        assert_ne!(old.ss_flags & libc::SS_DISABLE, 0, "flags {:#x}", old.ss_flags);
    })
    .await?;
    Ok(())
}
