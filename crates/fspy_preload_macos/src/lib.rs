// Compile as an empty crate on other targets.

#[cfg(target_os = "macos")]
mod client;
#[cfg(target_os = "macos")]
mod interceptions;
#[cfg(target_os = "macos")]
mod libc;
#[cfg(target_os = "macos")]
mod macros;
