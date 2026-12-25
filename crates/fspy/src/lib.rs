pub mod error;

mod ipc;

#[cfg(target_os = "linux")]
#[path = "./linux/mod.rs"]
mod os_impl;

#[cfg(target_os = "macos")]
#[path = "./macos/mod.rs"]
mod os_impl;

#[cfg(target_os = "windows")]
#[path = "./windows/mod.rs"]
mod os_impl;

mod child;
mod command;
mod resolve;

use std::sync::LazyLock;

pub use child::ChildProcess;
pub use command::Command;
pub use error::TrackingIncomplete;
pub use fspy_protocol::access::{Path, PathAccess};
pub use ipc::{PathAccessIterable, Tracker};
use os_impl::SpyImpl;

pub(crate) static SPY_IMPL: LazyLock<SpyImpl> =
    LazyLock::new(|| SpyImpl::init().expect("Failed to initialize global spy"));
