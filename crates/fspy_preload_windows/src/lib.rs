#![cfg(windows)]
#![cfg_attr(not(test), no_std)]
// `std::thread_local!` expands to this attribute, which `core` doesn't wrap.
#![feature(thread_local)]
// `eh_personality` has no stable counterpart.
#![cfg_attr(
    not(any(test, feature = "std")),
    feature(lang_items),
    allow(internal_features, reason = "a library without `std` must define `eh_personality`")
)]

extern crate alloc;
#[cfg(all(feature = "std", not(test)))]
extern crate std;

#[cfg(not(any(test, feature = "std")))]
mod runtime;
pub mod windows;
