//! A thread may unmap its alternate signal stack while it is still
//! registered, as Wasmtime does when a thread exits. The tracker's `SIGSYS`
//! frames, which the kernel writes to the alternate stack, must not land
//! there.
#![cfg(target_os = "linux")]

mod test_utils;

use std::{
    ffi::{CString, c_void},
    fs::File,
    mem::MaybeUninit,
    ptr::{null, null_mut},
    sync::atomic::{AtomicPtr, Ordering},
};

use fspy::PathAccess;
use linux_raw_sys::general::SS_AUTODISARM;
use test_log::test;
use test_utils::assert_contains;

fn map_stack(size: usize) -> *mut c_void {
    // SAFETY: a fresh anonymous mapping aliases nothing.
    let stack = unsafe {
        libc::mmap(
            null_mut(),
            size,
            libc::PROT_READ | libc::PROT_WRITE,
            libc::MAP_PRIVATE | libc::MAP_ANONYMOUS,
            -1,
            0,
        )
    };
    assert_ne!(stack, libc::MAP_FAILED);
    stack
}

#[test(tokio::test)]
async fn trap_after_unmapping_alternate_stack() -> anyhow::Result<()> {
    let tmp_dir = tempfile::tempdir()?;
    let tmp_path = tmp_dir.path().join("hello");
    let tmp_path_str = tmp_path.to_str().unwrap().to_owned();
    let accesses = track_fn!(tmp_path_str, |tmp_path_str: String| {
        let size = 256 << 10;
        let stack = map_stack(size);
        // SAFETY: the stack is a fresh mapping, and `old` is written before
        // it is read.
        unsafe {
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

/// The kernel accepts any size past the minimum, even one no mapping can
/// have. A range that large also spans the tracker's own stacks, which the
/// kernel then counts as on it.
#[test(tokio::test)]
async fn trap_after_registering_huge_alternate_stack() -> anyhow::Result<()> {
    let tmp_dir = tempfile::tempdir()?;
    let tmp_path = tmp_dir.path().join("hello");
    let tmp_path_str = tmp_path.to_str().unwrap().to_owned();
    let accesses = track_fn!(tmp_path_str, |tmp_path_str: String| {
        let new =
            libc::stack_t { ss_sp: map_stack(64 << 10), ss_flags: 0, ss_size: usize::MAX - 47 };
        // SAFETY: `new` is a `stack_t`.
        assert_eq!(unsafe { libc::sigaltstack(&raw const new, null_mut()) }, 0);
        let _ = File::open(tmp_path_str);
    })
    .await?;
    assert_contains(&accesses, &tmp_path, PathAccess::Read);
    Ok(())
}

static HANDLER_PATH: AtomicPtr<libc::c_char> = AtomicPtr::new(null_mut());

extern "C" fn register_and_open(_: libc::c_int) {
    let size = 64 << 10;
    let new = libc::stack_t {
        ss_sp: map_stack(size),
        ss_flags: SS_AUTODISARM.cast_signed(),
        ss_size: size,
    };
    // SAFETY: `new` is a `stack_t`, and the path is a C string.
    unsafe {
        assert_eq!(libc::sigaltstack(&raw const new, null_mut()), 0);
        let fd = libc::openat(libc::AT_FDCWD, HANDLER_PATH.load(Ordering::Relaxed), libc::O_RDONLY);
        if fd >= 0 {
            libc::close(fd);
        }
    }
}

/// A handler on an `SS_AUTODISARM` stack runs with the stack disabled, so it
/// may register another one. Its next trap must not land on the stack it
/// runs on.
#[test(tokio::test)]
async fn register_from_handler_on_autodisarm_stack() -> anyhow::Result<()> {
    let tmp_dir = tempfile::tempdir()?;
    let tmp_path = tmp_dir.path().join("hello");
    let tmp_path_str = tmp_path.to_str().unwrap().to_owned();
    let accesses = track_fn!(tmp_path_str, |tmp_path_str: String| {
        HANDLER_PATH.store(CString::new(tmp_path_str).unwrap().into_raw(), Ordering::Relaxed);
        let size = 64 << 10;
        let stack = libc::stack_t {
            ss_sp: map_stack(size),
            ss_flags: SS_AUTODISARM.cast_signed(),
            ss_size: size,
        };
        // SAFETY: an all-zero `sigaction` is valid, `stack` is a `stack_t`,
        // and the handler has the signature `sa_handler` needs.
        unsafe {
            assert_eq!(libc::sigaltstack(&raw const stack, null_mut()), 0);
            let mut action: libc::sigaction = core::mem::zeroed();
            action.sa_sigaction = register_and_open as *const () as usize;
            action.sa_flags = libc::SA_ONSTACK;
            assert_eq!(libc::sigaction(libc::SIGUSR1, &raw const action, null_mut()), 0);
            assert_eq!(libc::raise(libc::SIGUSR1), 0);
        }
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
