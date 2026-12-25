//! Memory mappings and page allocation.
//!
//! Linux and macOS share the functions named after `mmap(2)` and related system
//! calls. Windows has its own set, named after the Win32 functions they call.

#[cfg(any(target_os = "linux", target_os = "none"))]
mod linux;
#[cfg(target_os = "macos")]
mod mac;
#[cfg(windows)]
mod windows;

#[cfg(any(target_os = "linux", target_os = "none"))]
use linux as imp;
#[cfg(target_os = "macos")]
use mac as imp;
#[cfg(windows)]
pub use windows::*;

#[cfg(any(target_os = "linux", target_os = "none", target_os = "macos"))]
mod unix {
    use core::ffi::c_void;

    use bitflags::bitflags;

    use super::imp;
    use crate::{BorrowedFd, Result};

    bitflags! {
        /// What a new mapping's pages may be used for.
        #[derive(Clone, Copy, Debug, Eq, PartialEq)]
        pub struct ProtFlags: u32 {
            /// Pages may be read.
            const READ = imp::PROT_READ;
            /// Pages may be written.
            const WRITE = imp::PROT_WRITE;
            /// Pages may be executed.
            const EXEC = imp::PROT_EXEC;
        }

        /// What [`mprotect`] permits a mapping's pages to be used for.
        #[derive(Clone, Copy, Debug, Eq, PartialEq)]
        pub struct MprotectFlags: u32 {
            /// Pages may be read.
            const READ = imp::PROT_READ;
            /// Pages may be written.
            const WRITE = imp::PROT_WRITE;
            /// Pages may be executed.
            const EXEC = imp::PROT_EXEC;
        }

        /// Who sees changes to a mapping, and where it is placed.
        #[derive(Clone, Copy, Debug, Eq, PartialEq)]
        pub struct MapFlags: u32 {
            /// Changes go to the file and are visible in other mappings of it.
            const SHARED = imp::MAP_SHARED;
            /// Changes are only visible in this mapping.
            const PRIVATE = imp::MAP_PRIVATE;
            /// Map at exactly the requested address, replacing what is mapped
            /// there. Available on Linux.
            #[cfg(any(target_os = "linux", target_os = "none"))]
            const FIXED = linux_raw_sys::general::MAP_FIXED;
            /// Map at exactly the requested address, or fail if something is
            /// mapped there. Linux before 4.17 ignores this flag and may
            /// return another address, so check the result. Available on
            /// Linux.
            #[cfg(any(target_os = "linux", target_os = "none"))]
            const FIXED_NOREPLACE = linux_raw_sys::general::MAP_FIXED_NOREPLACE;
        }
    }

    /// Maps `length` bytes of the file open at `fd`, starting at `offset`, and
    /// returns the address.
    ///
    /// `address` is a hint unless `flags` say otherwise. Pass null to let the
    /// system choose.
    ///
    /// # Errors
    ///
    /// Returns the error from `mmap(2)`. On macOS, an `offset` larger than
    /// `i64::MAX` fails with [`Error::OVERFLOW`](crate::Error::OVERFLOW).
    ///
    /// # Safety
    ///
    /// The mapping must not replace memory that is in use, which `FIXED` can
    /// do. Code that uses the mapping has to allow for other processes changing
    /// the file, and must not access pages past its end.
    pub unsafe fn mmap(
        address: *mut c_void,
        length: usize,
        protection: ProtFlags,
        flags: MapFlags,
        fd: BorrowedFd<'_>,
        offset: u64,
    ) -> Result<*mut c_void> {
        // SAFETY: forwarded from this function's contract.
        unsafe { imp::mmap(address, length, protection, flags, fd, offset) }
    }

    /// Maps `length` bytes of zeroed memory that isn't backed by a file, and
    /// returns the address.
    ///
    /// `address` is a hint unless `flags` say otherwise. Pass null to let the
    /// system choose.
    ///
    /// # Errors
    ///
    /// Returns the error from `mmap(2)`.
    ///
    /// # Safety
    ///
    /// The mapping must not replace memory that is in use, which `FIXED` can
    /// do.
    pub unsafe fn mmap_anonymous(
        address: *mut c_void,
        length: usize,
        protection: ProtFlags,
        flags: MapFlags,
    ) -> Result<*mut c_void> {
        // SAFETY: forwarded from this function's contract.
        unsafe { imp::mmap_anonymous(address, length, protection, flags) }
    }

    /// Changes what the pages in `address..address + length` may be used for.
    /// `address` must be aligned to the page size.
    ///
    /// # Errors
    ///
    /// Returns the error from `mprotect(2)`.
    ///
    /// # Safety
    ///
    /// The whole range must be mapped, and nothing may use it in a way that
    /// `protection` doesn't permit. That includes holding a reference to it.
    pub unsafe fn mprotect(
        address: *mut c_void,
        length: usize,
        protection: MprotectFlags,
    ) -> Result<()> {
        // SAFETY: forwarded from this function's contract.
        unsafe { imp::mprotect(address, length, protection) }
    }

    /// How a program is going to access a mapping, for [`madvise`].
    #[derive(Clone, Copy, Debug, Eq, PartialEq)]
    pub enum Advice {
        /// In no particular order, so the system shouldn't read the pages
        /// around the one that is accessed (`MADV_RANDOM`).
        Random,
    }

    /// Tells the system how the program is going to access
    /// `address..address + length`. `address` must be aligned to the page size.
    ///
    /// # Errors
    ///
    /// Returns the error from `madvise(2)`.
    ///
    /// # Safety
    ///
    /// The range must be mapped, and the mapping must belong to the caller.
    pub unsafe fn madvise(address: *mut c_void, length: usize, advice: Advice) -> Result<()> {
        // SAFETY: forwarded from this function's contract.
        unsafe { imp::madvise(address, length, advice) }
    }

    /// Unmaps `address..address + length`. `address` must be aligned to the page
    /// size.
    ///
    /// # Errors
    ///
    /// Returns the error from `munmap(2)`.
    ///
    /// # Safety
    ///
    /// The mapping must belong to the caller, and nothing may use the range
    /// afterwards.
    pub unsafe fn munmap(address: *mut c_void, length: usize) -> Result<()> {
        // SAFETY: forwarded from this function's contract.
        unsafe { imp::munmap(address, length) }
    }
}

#[cfg(any(target_os = "linux", target_os = "none", target_os = "macos"))]
pub use unix::*;
