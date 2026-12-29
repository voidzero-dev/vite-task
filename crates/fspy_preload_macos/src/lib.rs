#![cfg_attr(all(target_os = "macos", not(test)), no_std)]
// `eh_personality` has no stable counterpart.
#![cfg_attr(
    all(target_os = "macos", not(any(test, feature = "std"))),
    feature(lang_items),
    allow(internal_features, reason = "a library without `std` must define `eh_personality`")
)]

// Compile as an empty crate on other targets.

#[cfg(target_os = "macos")]
extern crate alloc;
#[cfg(all(target_os = "macos", feature = "std", not(test)))]
extern crate std;

#[cfg(target_os = "macos")]
mod client;
#[cfg(target_os = "macos")]
mod interceptions;
#[cfg(target_os = "macos")]
mod libc;
#[cfg(target_os = "macos")]
mod macros;
#[cfg(all(target_os = "macos", not(any(test, feature = "std"))))]
mod runtime;
