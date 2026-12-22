//! What an exec call does before the new program runs: which file runs,
//! with which arguments, and which errno the call fails with.
//!
//! On Linux this is what the kernel's `execve` would do up to its point of
//! no return, since fspy's launcher, not the kernel, loads the program. On
//! macOS it is what libc's exec family and `posix_spawn` would do. Launch
//! sites call [`Exec::resolve`] and add no checks of their own; see the
//! crate's README for the scope and its limitations.
//!
//! Strings live in a caller-supplied allocator.
#![cfg(any(target_os = "linux", target_os = "macos", target_os = "none"))]
#![cfg_attr(not(test), no_std)]

extern crate alloc;

#[cfg(any(target_os = "linux", target_os = "none"))]
mod elf;
mod exec;
mod raw_exec;
mod shebang;
#[cfg(target_os = "macos")]
mod which;

pub use exec::{Env, Exec, ExecResolveConfig};
pub use raw_exec::RawExec;
