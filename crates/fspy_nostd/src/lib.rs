//! System calls and C strings for code that can't use `std` or allocate.
//!
//! # Where it can be used
//!
//! Nothing in this crate allocates, takes a lock of its own, or needs
//! initialization, so it works before `main` and in these places:
//!
//! - On Linux and macOS, in a signal handler, and in the child of `fork()` in a
//!   multithreaded process. `malloc` can deadlock in both, because its lock may
//!   be held by code that can't continue. On macOS, a failed call sets `errno`,
//!   so a signal handler should save and restore it.
//! - On Windows, in `DllMain`. `std` isn't fully supported there, since it
//!   initializes some of its state on first use. The functions here don't load
//!   DLLs, except that `get_proc_address` can for an export that is forwarded
//!   to another DLL.
//! - In a Linux program without libc. The crate makes system calls directly.
//!   Other dependencies may still reference libc functions, so check that the
//!   program links without it.
//!
//! On macOS, calls go through libSystem.
//!
//! # Targets without an OS
//!
//! When `target_os` is `none`, the crate takes the code to be running in a
//! Linux process, and provides the same API as on Linux.

// Rules for anything exported from this crate:
//
// - Don't allocate, lock, or initialize global state lazily behind the caller's
//   back. An atomic cache like the one in `param::page_size` is fine. Write to
//   storage the caller provides; `fspy_nostd_alloc` has the allocating
//   versions.
// - On Linux and macOS, be async-signal-safe. fspy interposes functions that
//   POSIX requires to be, so programs call them in signal handlers and after
//   `fork()`.
// - On Windows, use only state that is initialized at compile time, and
//   functions that are safe under the loader lock. `std` isn't: see the
//   `DllMain` deadlock in https://github.com/rust-lang/rust/issues/99341.
// - On Linux, use raw system calls, with constants and structures from
//   `linux-raw-sys`. The launcher has no libc.

#![cfg_attr(not(test), no_std)]

mod c_str;
#[cfg(any(target_os = "linux", target_os = "none"))]
mod entry;
mod error;
#[cfg(any(target_os = "linux", target_os = "none", target_os = "macos"))]
mod fd;
#[cfg(any(target_os = "linux", target_os = "none"))]
#[doc(hidden)]
pub mod no_global_alloc;
#[cfg(any(target_os = "linux", target_os = "none"))]
mod panic;
#[cfg(windows)]
mod windows;

#[cfg(any(target_os = "linux", target_os = "none", target_os = "macos"))]
pub mod env;
#[cfg(any(target_os = "linux", target_os = "none", target_os = "macos", windows))]
pub mod fs;
#[cfg(any(target_os = "linux", target_os = "none", target_os = "macos"))]
pub mod io;
#[cfg(any(target_os = "linux", target_os = "none", target_os = "macos", windows))]
pub mod mm;
#[cfg(any(target_os = "linux", target_os = "none", target_os = "macos"))]
pub mod param;
#[cfg(any(target_os = "linux", target_os = "none", target_os = "macos"))]
pub mod stdio;
#[cfg(any(target_os = "linux", target_os = "none"))]
pub mod thread;

pub use c_str::{CStr, CStrUnit, Fat, OsCStr, Thin, Units, WideCStr};
pub use error::{Error, Result};
#[cfg(any(target_os = "linux", target_os = "none", target_os = "macos"))]
pub use fd::{BorrowedFd, CWD, OwnedFd, RawFd};
#[cfg(any(target_os = "linux", target_os = "none"))]
#[doc(hidden)]
pub use panic::handle as __panic_handler;
#[cfg(windows)]
pub use windows::{
    BorrowedHandle, IsWow64Process2, OwnedHandle, RawHandle, SecurityAttributes, bool_result,
    current_process, get_is_wow64_process2, get_module_handle, get_proc_address,
    get_process_machine, is_wow64_process, query_process_image_name,
};
#[cfg(windows)]
#[doc(hidden)]
pub use windows_sys::w as __wide_cstr_literal;

/// Makes a `'static` UTF-16 [`WideCStr`] from a string literal, adding the
/// terminating NUL.
///
/// ```
/// # #[cfg(windows)] {
/// let name = fspy_nostd::wide_cstr!("kernel32.dll");
/// assert_eq!(name.count().len_with_nul(), 13);
/// # }
/// ```
#[cfg(windows)]
#[macro_export]
macro_rules! wide_cstr {
    ($literal:literal) => {{
        // SAFETY: `windows-sys` transcodes the literal into static UTF-16
        // storage and appends its NUL terminator.
        unsafe {
            $crate::WideCStr::<$crate::Thin>::from_ptr($crate::__wide_cstr_literal!($literal))
        }
    }};
}
