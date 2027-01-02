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
