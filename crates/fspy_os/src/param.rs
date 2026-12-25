//! The memory page size, on Linux and macOS.

#[cfg(any(target_os = "linux", target_os = "none"))]
pub use linux::page_size;
#[cfg(target_os = "macos")]
pub use mac::page_size;

#[cfg(any(target_os = "linux", target_os = "none"))]
mod linux {
    use core::{
        ptr,
        sync::atomic::{AtomicUsize, Ordering},
    };

    use crate::mm::{self, MapFlags, MprotectFlags, ProtFlags};

    /// Smallest page size of any Linux configuration; the probe starts
    /// here.
    const MIN_PROBE_PAGE: usize = 4096;
    /// Generous upper bound for the probe; no supported configuration uses
    /// larger pages.
    const MAX_PROBE_PAGE: usize = 1 << 20;

    /// Returns the size of a memory page, or 0 if it can't be determined.
    ///
    /// The first call finds the size by mapping some memory. It returns 0 if
    /// that fails, for example when out of memory, and the next call tries
    /// again. Once found, the size is cached.
    #[must_use]
    pub fn page_size() -> usize {
        static CACHE: AtomicUsize = AtomicUsize::new(0);
        let cached = CACHE.load(Ordering::Relaxed);
        if cached != 0 {
            return cached;
        }
        let page = probe_page_size();
        if page != 0 {
            // Every probe returns the same value; the cache only avoids
            // repeated probing.
            CACHE.store(page, Ordering::Relaxed);
        }
        page
    }

    /// Finds the page size by trying `mprotect` at different addresses.
    ///
    /// `mmap` returns a page-aligned address, and `mprotect` fails with
    /// `EINVAL` unless its address is page-aligned, on every kernel version.
    /// So the first power-of-two offset into a mapping that `mprotect`
    /// accepts is the page size.
    ///
    /// The kernel also puts the page size in the auxiliary vector, but this
    /// crate has no way to read it that always works. Only the code at the
    /// program's entry point, a libc or ld.so, sees the vector on the initial
    /// stack. `prctl(PR_GET_AUXV)` needs Linux 6.4, and `/proc/self/auxv`
    /// needs `/proc` to be mounted.
    #[cold]
    fn probe_page_size() -> usize {
        // Large enough that every probe below stays inside the mapping
        // even after the kernel rounds the one-byte length up to a full
        // page.
        const SCRATCH_LEN: usize = 2 * MAX_PROBE_PAGE;

        // SAFETY: a fresh anonymous private mapping at no particular
        // address has no memory-safety preconditions.
        let Ok(base) = (unsafe {
            mm::mmap_anonymous(
                ptr::null_mut(),
                SCRATCH_LEN,
                ProtFlags::READ | ProtFlags::WRITE,
                MapFlags::PRIVATE,
            )
        }) else {
            return 0;
        };
        let mut page = 0;
        let mut offset = MIN_PROBE_PAGE;
        while offset <= MAX_PROBE_PAGE {
            // SAFETY: `base + offset` (plus the page-rounded single byte)
            // lies within the scratch mapping, which we exclusively own;
            // the protection flags match the mapping's existing ones.
            let accepted = unsafe {
                mm::mprotect(
                    base.cast::<u8>().add(offset).cast(),
                    1,
                    MprotectFlags::READ | MprotectFlags::WRITE,
                )
            }
            .is_ok();
            if accepted {
                page = offset;
                break;
            }
            offset *= 2;
        }
        // SAFETY: releasing the scratch mapping created above; nothing
        // uses it afterwards.
        let _ = unsafe { mm::munmap(base, SCRATCH_LEN) };
        page
    }

    #[cfg(test)]
    mod tests {
        use super::*;

        #[test]
        fn probe_is_stable_and_cached() {
            assert_eq!(probe_page_size(), page_size());
            assert_eq!(page_size(), page_size());
            #[cfg(target_arch = "x86_64")]
            assert_eq!(page_size(), 4096);
        }
    }
}

#[cfg(target_os = "macos")]
mod mac {
    /// Returns the size of a memory page, or 0 if it can't be determined.
    #[must_use]
    pub fn page_size() -> usize {
        // SAFETY: `sysconf` accepts this constant by value and accesses no
        // caller-owned memory.
        let page = unsafe { libc::sysconf(libc::_SC_PAGESIZE) };
        usize::try_from(page).unwrap_or(0)
    }
}
