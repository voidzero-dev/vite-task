//! Internal to [`fspy`](https://docs.rs/fspy). Its API can change in any
//! release, so don't depend on it directly.
#![doc(hidden)]
#![cfg_attr(not(feature = "std"), no_std)]

#[cfg(not(windows))]
extern crate alloc;

pub mod access;
pub mod channel;
#[cfg(not(windows))]
mod codec;
#[cfg(any(target_os = "linux", target_os = "none"))]
pub mod linux;
#[cfg(target_os = "macos")]
pub mod macos;
#[cfg(not(windows))]
pub mod probe;
#[cfg(windows)]
pub mod windows;
