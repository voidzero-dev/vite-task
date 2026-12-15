//! Private stacks for the `SIGSYS` handler.
//!
//! A trapped syscall can come from code running on a tiny stack, such as
//! musl's `posix_spawn` child, so the handler runs on a stack of its own.
//! Stacks are cached for reuse: syscalls trap often, and mapping a stack for
//! each would cost two syscalls and TLB shootdowns in threaded programs.
//!
//! A `vfork` child that successfully execs from the handler never returns
//! its stack, which stays mapped in the parent until a later trap frees it
//! (see `reclaim`).

use core::{
    ptr,
    sync::atomic::{AtomicUsize, Ordering},
};

use fspy_nostd::mm::{self, MapFlags, ProtFlags};

/// Unoptimized builds of an exec callback, which resolves the program and
/// rebuilds its arguments, need more than 128 KiB.
const STACK_SIZE: usize = 256 * 1024;
const SLOTS: usize = 16;

/// Tops of cached stacks; `0` marks an empty slot.
static CACHE: [AtomicUsize; SLOTS] = [const { AtomicUsize::new(0) }; SLOTS];

/// The guard page size: the largest page size Linux uses on the supported
/// architectures, so it covers at least one page.
const GUARD_SIZE: usize = 64 * 1024;

/// Returns the top of a free stack, or `0` if none can be mapped, in which
/// case the handler stays on the current stack.
pub extern "C" fn acquire() -> usize {
    for slot in &CACHE {
        let top = slot.load(Ordering::Relaxed);
        if top != 0 && slot.compare_exchange(top, 0, Ordering::Acquire, Ordering::Relaxed).is_ok() {
            return top;
        }
    }
    // SAFETY: a fresh anonymous mapping aliases nothing.
    let Ok(base) = (unsafe {
        mm::mmap_anonymous(
            ptr::null_mut(),
            GUARD_SIZE + STACK_SIZE,
            ProtFlags::empty(),
            MapFlags::PRIVATE,
        )
    }) else {
        return 0;
    };
    let stack = base.cast::<u8>().wrapping_add(GUARD_SIZE).cast();
    // SAFETY: `stack..stack + STACK_SIZE` lies in the mapping above.
    if unsafe {
        mm::mprotect(stack, STACK_SIZE, mm::MprotectFlags::READ | mm::MprotectFlags::WRITE)
    }
    .is_err()
    {
        // SAFETY: the mapping is unused.
        let _ = unsafe { mm::munmap(base, GUARD_SIZE + STACK_SIZE) };
        return 0;
    }
    stack.expose_provenance() + STACK_SIZE
}

/// Returns a stack from [`acquire`] to the cache, or unmaps it when the
/// cache is full.
pub extern "C" fn release(top: usize) {
    for slot in &CACHE {
        if slot.compare_exchange(0, top, Ordering::Release, Ordering::Relaxed).is_ok() {
            return;
        }
    }
    let base = ptr::with_exposed_provenance_mut(top - STACK_SIZE - GUARD_SIZE);
    // SAFETY: the handler that used this stack has switched back off it.
    let _ = unsafe { mm::munmap(base, GUARD_SIZE + STACK_SIZE) };
}
