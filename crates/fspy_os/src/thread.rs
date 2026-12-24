//! The calling thread's clear-tid address and name, on Linux.
//!
//! When a thread exits, the kernel writes 0 to its clear-tid address and wakes
//! a futex waiter there. It does the same when the thread calls `exec` while
//! another task shares its memory. A libc sets the address for every thread it
//! creates, and joins the thread by waiting on it.

use core::sync::atomic::AtomicI32;

use linux_raw_sys::prctl::{PR_GET_TID_ADDRESS, PR_SET_NAME};
use syscalls::Sysno;

use crate::{CStr, Error, Result, Thin};

/// Sets the calling thread's clear-tid address, or clears it with `None`.
///
/// This replaces the current address. If a libc set it, replacing it breaks
/// joining the thread, so check first that [`tid_address`] returns 0.
pub fn set_tid_address(word: Option<&'static AtomicI32>) {
    let address = word.map_or(0, |word| word.as_ptr().expose_provenance());
    // SAFETY: the kernel writes to the address only while it is registered,
    // and a `'static` atomic outlives the thread.
    let _ = unsafe { syscalls::raw::syscall1(Sysno::set_tid_address as usize, address) };
}

/// Returns the calling thread's clear-tid address, or 0 if it has none.
///
/// # Errors
///
/// Returns [`Error::INVAL`] if the kernel was built without
/// `CONFIG_CHECKPOINT_RESTORE`, or another error from
/// `prctl(PR_GET_TID_ADDRESS)`.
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

/// Sets the calling thread's name, which `/proc` shows as `comm`. The kernel
/// keeps the first 15 bytes.
///
/// # Errors
///
/// Returns the error from `prctl(PR_SET_NAME)`.
pub fn set_name(name: CStr<'_, Thin>) -> Result<()> {
    // SAFETY: the kernel reads `name` as a C string, which it is.
    unsafe {
        syscalls::syscall2(Sysno::prctl, PR_SET_NAME as usize, name.as_ptr().expose_provenance())
    }
    .map_err(Error::from)?;
    Ok(())
}
