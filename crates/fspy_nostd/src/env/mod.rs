//! The process's arguments and environment, on Linux and macOS.
//!
//! [`current`] works on both. The strings are borrowed from the process's own
//! memory, and get the lifetime `'static` because nothing in the program owns
//! them. That is why it is unsafe: the caller has to make sure that they don't
//! change.
//!
//! On macOS, `args` and `envs` return the same strings without their lengths.
//!
//! On Linux, `current` needs `/proc`. A program that defines its own entry
//! point can use `InitialStack` instead, which reads the stack that the kernel
//! passes to it.

use bstr::BStr;

use crate::{CStr, Fat};

// The parser is portable Rust; also exercise its synthetic layouts on macOS.
#[cfg(any(target_os = "linux", target_os = "none", test))]
mod initial_stack;
#[cfg(any(target_os = "linux", target_os = "none"))]
mod linux;
#[cfg(target_os = "macos")]
mod mac;

#[cfg(any(target_os = "linux", target_os = "none"))]
pub use initial_stack::{AuxEntry, InitialStack};
#[cfg(any(target_os = "linux", target_os = "none"))]
pub use linux::{Current, FatArgs, FatEnvs, current};
#[cfg(target_os = "macos")]
pub use mac::{Current, FatArgs, FatEnvs, ThinArgs, ThinEnvs, args, current, envs};

/// The name and value of an environment variable, split at the first `=`.
///
/// The value of `NAME=` is an empty string. An entry without `=` is all name,
/// and its value is `None`.
pub type Entry<R = Fat> = (&'static BStr, Option<CStr<'static, R>>);
