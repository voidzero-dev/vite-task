//! Exec representation and resolution (`PATH` search and `#!` shebang
//! parsing), allocated in a caller-supplied allocator.
#![cfg(any(target_os = "linux", target_os = "macos", target_os = "none"))]
#![cfg_attr(not(test), no_std)]

mod exec;
mod raw_exec;
mod shebang;
mod which;

pub use exec::{Env, Exec, ExecResolveConfig};
pub use raw_exec::RawExec;
