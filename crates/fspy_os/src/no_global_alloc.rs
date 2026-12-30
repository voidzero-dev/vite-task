use core::alloc::{GlobalAlloc, Layout};

#[doc(hidden)]
pub struct ForbiddenGlobalAllocator;

#[cfg(not(windows))]
unsafe extern "C" {
    // Do not return `!`: allocator calls carry optimizer attributes
    // that can erase calls to a known non-returning implementation.
    fn __fspy_global_allocator_must_not_be_used() -> *mut u8;
}

/// The message of the panic when a Windows library uses the global allocator.
/// The library contains it only if code that can run does.
#[cfg(windows)]
#[doc(hidden)]
pub const GLOBAL_ALLOCATOR_USED: &str = "fspy: the global allocator must not be used";

/// Stands in for the undefined function of the same name on other platforms.
#[cfg(windows)]
#[inline(never)]
unsafe fn __fspy_global_allocator_must_not_be_used() -> *mut u8 {
    // Hide that this never returns, for the reason given there.
    assert!(!core::hint::black_box(true), "{GLOBAL_ALLOCATOR_USED}");
    core::ptr::null_mut()
}

// SAFETY: no operation returns memory. On Windows, each panics. On other
// platforms, none can execute: any retained call fails to link because the
// referenced symbol has no definition.
unsafe impl GlobalAlloc for ForbiddenGlobalAllocator {
    unsafe fn alloc(&self, _: Layout) -> *mut u8 {
        // SAFETY: this never returns; see above.
        unsafe { __fspy_global_allocator_must_not_be_used() }
    }

    unsafe fn dealloc(&self, _: *mut u8, _: Layout) {
        // SAFETY: this never returns; see above.
        unsafe { __fspy_global_allocator_must_not_be_used() };
    }

    unsafe fn alloc_zeroed(&self, _: Layout) -> *mut u8 {
        // SAFETY: this never returns; see above.
        unsafe { __fspy_global_allocator_must_not_be_used() }
    }

    unsafe fn realloc(&self, _: *mut u8, _: Layout, _: usize) -> *mut u8 {
        // SAFETY: this never returns; see above.
        unsafe { __fspy_global_allocator_must_not_be_used() }
    }
}

/// Makes linking fail if the program uses the global allocator, or on Windows,
/// makes using it panic.
///
/// Invoke it once in the final binary, as `fspy_os::no_global_alloc!()`. A
/// program that links `alloc` has to define a global allocator, even if it only
/// uses collections with their own allocators. This defines one that calls a
/// function that doesn't exist, `__fspy_global_allocator_must_not_be_used`, so
/// the linker reports it as undefined.
///
/// Calls that the compiler or linker removes as unused are not reported. The
/// linker must be set to reject undefined symbols, which is not the default for
/// shared libraries on Linux.
///
/// Windows linkers also report calls in unused code, unless LTO has removed it.
/// So there, using the global allocator panics instead, with a message that the
/// linker leaves out with the unused code. Test that the linked file doesn't
/// contain `fspy_os::no_global_alloc::GLOBAL_ALLOCATOR_USED`.
#[macro_export]
macro_rules! no_global_alloc {
    () => {
        const _: () = {
            #[::core::prelude::v1::global_allocator]
            static ALLOCATOR: $crate::no_global_alloc::ForbiddenGlobalAllocator =
                $crate::no_global_alloc::ForbiddenGlobalAllocator;
        };
    };
}
