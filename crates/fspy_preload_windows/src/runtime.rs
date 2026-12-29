//! What `std` would otherwise provide to this library.

fspy_os::panic_handler!();
fspy_os::no_global_alloc!();

/// Never called: a panic ends the process without unwinding. The precompiled
/// `core` and `alloc` refer to it.
#[lang = "eh_personality"]
const extern "C" fn eh_personality() {}

// The C runtime, which has the DLL's entry point, `memcpy` and what thread-local
// storage needs.
#[cfg_attr(target_feature = "crt-static", link(name = "libcmt"))]
#[cfg_attr(not(target_feature = "crt-static"), link(name = "msvcrt"))]
unsafe extern "C" {}

/// Defines the function that `no_global_alloc!` leaves undefined, so that
/// builds without LTO link. Windows linkers look for undefined symbols before
/// they remove unused code, and only LTO removes the unused calls to it earlier.
#[cfg(debug_assertions)]
#[unsafe(no_mangle)]
extern "C" fn __fspy_global_allocator_must_not_be_used() -> *mut u8 {
    panic!("the fspy preload used the global allocator")
}
