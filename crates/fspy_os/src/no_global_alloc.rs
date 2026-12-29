use core::alloc::{GlobalAlloc, Layout};

#[doc(hidden)]
pub struct ForbiddenGlobalAllocator;

unsafe extern "C" {
    // Do not return `!`: allocator calls carry optimizer attributes
    // that can erase calls to a known non-returning implementation.
    fn __fspy_global_allocator_must_not_be_used() -> *mut u8;
}

// SAFETY: no operation can execute: any retained call fails to link
// because the referenced symbol has no definition.
unsafe impl GlobalAlloc for ForbiddenGlobalAllocator {
    unsafe fn alloc(&self, _: Layout) -> *mut u8 {
        // SAFETY: this symbol must remain undefined; see above.
        unsafe { __fspy_global_allocator_must_not_be_used() }
    }

    unsafe fn dealloc(&self, _: *mut u8, _: Layout) {
        // SAFETY: this symbol must remain undefined; see above.
        unsafe { __fspy_global_allocator_must_not_be_used() };
    }

    unsafe fn alloc_zeroed(&self, _: Layout) -> *mut u8 {
        // SAFETY: this symbol must remain undefined; see above.
        unsafe { __fspy_global_allocator_must_not_be_used() }
    }

    unsafe fn realloc(&self, _: *mut u8, _: Layout, _: usize) -> *mut u8 {
        // SAFETY: this symbol must remain undefined; see above.
        unsafe { __fspy_global_allocator_must_not_be_used() }
    }
}

/// Makes linking fail if the program uses the global allocator.
///
/// Invoke it once in the final binary, as `fspy_os::no_global_alloc!()`. A
/// program that links `alloc` has to define a global allocator, even if it only
/// uses collections with their own allocators. This defines one that calls a
/// function that doesn't exist, `__fspy_global_allocator_must_not_be_used`, so
/// the linker reports it as undefined.
///
/// Calls that the compiler or linker removes as unused are not reported. The
/// linker must be set to reject undefined symbols, which is not the default for
/// shared libraries on Linux. Windows linkers also report calls in unused code,
/// so link with LTO there, which removes it first.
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
