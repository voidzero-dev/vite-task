//! The calling thread's clear-tid address and name.
//!
//! When a thread exits, or execs while another task shares its memory, the
//! kernel writes 0 to the address registered for it and wakes a futex waiter
//! there. A libc registers one for every thread it creates, and joins the
//! thread by waiting on it.

use core::sync::atomic::AtomicI32;

use linux_raw_sys::prctl::{PR_GET_TID_ADDRESS, PR_SET_NAME};
use syscalls::Sysno;

use crate::{CStr, Error, Result, Thin};

/// Registers `word` as the calling thread's clear-tid address, or none.
///
/// It replaces the address registered before, so replace only one that
/// [`tid_address`] reports as NULL: a libc needs its own to join the thread.
pub fn set_tid_address(word: Option<&'static AtomicI32>) {
    let address = word.map_or(0, |word| word.as_ptr().expose_provenance());
    // SAFETY: the kernel writes to the address only while it is registered,
    // and a `'static` atomic outlives the thread.
    let _ = unsafe { syscalls::raw::syscall1(Sysno::set_tid_address as usize, address) };
}

/// Returns the calling thread's clear-tid address, or 0 for none. Fails with
/// `EINVAL` on a kernel built without `CONFIG_CHECKPOINT_RESTORE`.
///
/// # Errors
///
/// Returns the error `prctl(PR_GET_TID_ADDRESS)` fails with.
pub fn tid_address() -> Result<usize> {
    let mut address = 0_usize;
    // SAFETY: the kernel writes a pointer-sized address to `address`.
    unsafe {
        syscalls::syscall2(
            Sysno::prctl,
            PR_GET_TID_ADDRESS as usize,
            (&raw mut address).expose_provenance(),
        )
    }
    .map_err(Error::from)?;
    Ok(address)
}

/// Names the calling thread, the `comm` that `/proc` shows. The kernel keeps
/// the first 15 bytes.
///
/// # Errors
///
/// Returns the error `prctl(PR_SET_NAME)` fails with.
pub fn set_name(name: CStr<'_, Thin>) -> Result<()> {
    // SAFETY: the kernel reads `name` as a C string, which it is.
    unsafe {
        syscalls::syscall2(Sysno::prctl, PR_SET_NAME as usize, name.as_ptr().expose_provenance())
    }
    .map_err(Error::from)?;
    Ok(())
}
