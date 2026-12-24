//! File system calls.
//!
//! Linux and macOS share most functions, which are named after their system
//! calls. Windows has its own set, named after the Win32 functions they call.
//! Functions that return a path write it to a buffer the caller passes in;
//! with the `alloc` feature enabled, `*_in` variants allocate into a
//! caller-supplied `Allocator` instead.

#[cfg(feature = "alloc")]
mod allocating;
#[cfg(any(target_os = "linux", target_os = "none"))]
mod linux;
#[cfg(target_os = "macos")]
mod mac;
#[cfg(any(target_os = "linux", target_os = "none", target_os = "macos"))]
mod unix;
#[cfg(windows)]
mod windows;

#[cfg(feature = "alloc")]
pub use allocating::*;
#[cfg(any(target_os = "linux", target_os = "none", target_os = "macos"))]
pub use unix::*;
#[cfg(windows)]
pub use windows::*;

#[cfg(all(test, any(target_os = "linux", target_os = "macos")))]
mod tests;
