//! What `std` would otherwise provide to this library.
//!
//! `std`'s panic handling and allocator call `malloc`, take locks and use
//! thread-local storage. The interceptions run wherever the program calls the
//! intercepted function, including in signal handlers and in the child of
//! `fork()`, where each of these can deadlock.

fspy_os::panic_handler!();
fspy_os::no_global_alloc!();

/// Never called: a panic aborts without unwinding. The precompiled `core` and
/// `alloc` refer to it.
#[lang = "eh_personality"]
const extern "C" fn eh_personality() {}

// `libc` leaves linking it to `std` when another crate turns its `std` feature
// on.
#[link(name = "System")]
unsafe extern "C" {}
