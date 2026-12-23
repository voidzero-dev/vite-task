use fspy_shared::ipc::AccessMode;
use fspy_shared_unix::probe::{PROBE_REPLY, is_probe_call};
use libc::{c_char, c_int};

use crate::{
    client::{convert::PathAt, handle_open},
    macros::intercept,
};

intercept!(access(64): unsafe extern "C" fn(pathname: *const c_char, mode: c_int) -> c_int);
unsafe extern "C" fn access(pathname: *const c_char, mode: c_int) -> c_int {
    // SAFETY: pathname is null or a valid C string pointer provided by the caller of the interposed function
    unsafe {
        handle_open(fspy_nostd::CStr::try_from_ptr(pathname.cast()), AccessMode::Read);
    }
    // SAFETY: calling the original libc access() with the same arguments forwarded from the interposed function
    unsafe { access::original()(pathname, mode) }
}

intercept!(faccessat(64): unsafe extern "C" fn(dirfd: c_int, pathname: *const c_char, mode: c_int, flags: c_int) -> c_int);
unsafe extern "C" fn faccessat(
    dirfd: c_int,
    pathname: *const c_char,
    mode: c_int,
    flags: c_int,
) -> c_int {
    if is_probe_call(dirfd, mode, flags) {
        return PROBE_REPLY;
    }
    // SAFETY: dirfd is -1 or a valid file descriptor, and pathname is null or a valid C string, provided by the caller of the interposed function
    unsafe {
        handle_open(PathAt::borrow_raw(dirfd, pathname), AccessMode::Read);
    }
    // SAFETY: calling the original libc faccessat() with the same arguments forwarded from the interposed function
    unsafe { faccessat::original()(dirfd, pathname, mode, flags) }
}
