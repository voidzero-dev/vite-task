//! Internal to [`fspy`](https://docs.rs/fspy). Its API can change in any
//! release, so don't depend on it directly.
#![doc(hidden)]
#![cfg(any(unix, target_os = "none"))]
#![cfg_attr(target_os = "none", no_std)]

extern crate alloc;

mod codec;
#[cfg(any(target_os = "linux", target_os = "none"))]
pub mod linux;
#[cfg(target_os = "macos")]
pub mod payload;
pub mod probe;
#[cfg(target_os = "macos")]
pub mod spawn;

#[cfg(target_os = "linux")]
mod elf;

#[cfg(target_os = "linux")] // exposed for verifying static executables in fspy tests
pub use elf::is_dynamically_linked_to_libc;
