//! Internal to [`fspy`](https://docs.rs/fspy). Its API can change in any
//! release, so don't depend on it directly.
#![doc(hidden)]
#![cfg_attr(target_os = "none", no_std)]

pub mod ipc;

#[cfg(windows)]
pub mod windows;

#[cfg(any(windows, test))]
mod windows_arch;
