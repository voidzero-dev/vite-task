//! Internal to [`fspy`](https://docs.rs/fspy). Its API can change in any
//! release, so don't depend on it directly.
#![doc(hidden)]
#![cfg(any(target_os = "linux", target_os = "macos", target_os = "none"))]
#![cfg_attr(not(test), no_std)]

extern crate alloc;

mod absolute;
#[cfg(any(target_os = "linux", target_os = "none"))]
mod elf;
mod exec;
mod raw_exec;
mod shebang;
#[cfg(target_os = "macos")]
mod which;

pub use absolute::absolute;
pub use exec::{Env, Exec, ExecResolveConfig};
pub use raw_exec::RawExec;
