use libc::FILE;

use crate::{
    client::{
        convert::{ModeStr, OpenFlags, PathAt},
        handle_open,
    },
    libc::{c_char, c_int},
    macros::intercept,
};

const fn has_mode_arg(o_flags: c_int) -> bool {
    if o_flags & libc::O_CREAT != 0 {
        return true;
    }
    #[cfg(target_os = "linux")]
    if o_flags & libc::O_TMPFILE != 0 {
        return true;
    }
    false
}

#[cfg(not(target_os = "macos"))]
type Mode = libc::mode_t;
#[cfg(target_os = "macos")] // https://github.com/tailhook/openat/issues/21#issuecomment-535914957
type Mode = c_int;

intercept!(open(64): unsafe extern "C" fn(*const c_char, c_int, args: ...) -> c_int);
unsafe extern "C" fn open(path: *const c_char, flags: c_int, mut args: ...) -> c_int {
    // SAFETY: path is a valid C string pointer provided by the caller of the interposed function
    unsafe { handle_open(fspy_nostd::CStr::from_ptr(path.cast()), OpenFlags(flags)) };
    if has_mode_arg(flags) {
        // SAFETY: when O_CREAT or O_TMPFILE is set, a mode_t argument is required by the open() contract
        let mode: Mode = unsafe { args.next_arg() };
        // SAFETY: calling the original libc open() with the same arguments forwarded from the interposed function
        unsafe { open::original()(path, flags, mode) }
    } else {
        // SAFETY: calling the original libc open() with the same arguments forwarded from the interposed function
        unsafe { open::original()(path, flags) }
    }
}

intercept!(openat(64): unsafe extern "C" fn(c_int, *const c_char, c_int, ...) -> c_int);
unsafe extern "C" fn openat(
    dirfd: c_int,
    path: *const c_char,
    flags: c_int,
    mut args: ...
) -> c_int {
    // SAFETY: dirfd is -1 or a valid file descriptor, and path is a valid C string, provided by the caller of the interposed function
    unsafe { handle_open(PathAt::borrow_raw(dirfd, path), OpenFlags(flags)) };

    if has_mode_arg(flags) {
        // https://github.com/tailhook/openat/issues/21#issuecomment-535914957
        // SAFETY: when O_CREAT or O_TMPFILE is set, a mode_t argument is required by the openat() contract
        let mode: Mode = unsafe { args.next_arg() };
        // SAFETY: calling the original libc openat() with the same arguments forwarded from the interposed function
        unsafe { openat::original()(dirfd, path, flags, mode) }
    } else {
        // SAFETY: calling the original libc openat() with the same arguments forwarded from the interposed function
        unsafe { openat::original()(dirfd, path, flags) }
    }
}

#[cfg(target_os = "macos")]
intercept!(open_nocancel: unsafe extern "C" fn(*const c_char, c_int, ...) -> c_int);
#[cfg(target_os = "macos")]
unsafe extern "C" fn open_nocancel(path: *const c_char, flags: c_int, mut args: ...) -> c_int {
    // SAFETY: path is a valid C string pointer provided by the caller of open$NOCANCEL
    unsafe { handle_open(fspy_nostd::CStr::from_ptr(path.cast()), OpenFlags(flags)) };
    if has_mode_arg(flags) {
        // SAFETY: O_CREAT requires a mode argument, matching the open$NOCANCEL contract
        let mode: Mode = unsafe { args.next_arg() };
        // SAFETY: calling the original libc open$NOCANCEL() with the same arguments forwarded from the interposed function
        unsafe { open_nocancel::original()(path, flags, mode) }
    } else {
        // SAFETY: calling the original libc open$NOCANCEL() with the same arguments forwarded from the interposed function
        unsafe { open_nocancel::original()(path, flags) }
    }
}

#[cfg(target_os = "macos")]
intercept!(openat_nocancel: unsafe extern "C" fn(c_int, *const c_char, c_int, ...) -> c_int);
#[cfg(target_os = "macos")]
unsafe extern "C" fn openat_nocancel(
    dirfd: c_int,
    path: *const c_char,
    flags: c_int,
    mut args: ...
) -> c_int {
    // SAFETY: dirfd is -1 or a valid file descriptor, and path is a valid C string, provided by the caller of openat$NOCANCEL
    unsafe { handle_open(PathAt::borrow_raw(dirfd, path), OpenFlags(flags)) };
    if has_mode_arg(flags) {
        // SAFETY: O_CREAT requires a mode argument, matching the openat$NOCANCEL contract
        let mode: Mode = unsafe { args.next_arg() };
        // SAFETY: calling the original libc openat$NOCANCEL() with the same arguments forwarded from the interposed function
        unsafe { openat_nocancel::original()(dirfd, path, flags, mode) }
    } else {
        // SAFETY: calling the original libc openat$NOCANCEL() with the same arguments forwarded from the interposed function
        unsafe { openat_nocancel::original()(dirfd, path, flags) }
    }
}

#[cfg(target_os = "macos")]
intercept!(open_dprotected_np: unsafe extern "C" fn(*const c_char, c_int, c_int, c_int, ...) -> c_int);
/// `open` with a data protection class for a file it creates. `copyfile(3)`
/// opens its destination with it.
#[cfg(target_os = "macos")]
unsafe extern "C" fn open_dprotected_np(
    path: *const c_char,
    flags: c_int,
    class: c_int,
    dpflags: c_int,
    mut args: ...
) -> c_int {
    // SAFETY: path is a valid C string pointer provided by the caller of the interposed function
    unsafe { handle_open(fspy_nostd::CStr::from_ptr(path.cast()), OpenFlags(flags)) };
    if has_mode_arg(flags) {
        // SAFETY: O_CREAT requires a mode argument, matching the open_dprotected_np() contract
        let mode: Mode = unsafe { args.next_arg() };
        // SAFETY: calling the original libc open_dprotected_np() with the same arguments forwarded from the interposed function
        unsafe { open_dprotected_np::original()(path, flags, class, dpflags, mode) }
    } else {
        // SAFETY: calling the original libc open_dprotected_np() with the same arguments forwarded from the interposed function
        unsafe { open_dprotected_np::original()(path, flags, class, dpflags) }
    }
}

intercept!(fopen(64): unsafe extern "C" fn(path: *const c_char, mode: *const c_char) -> *mut FILE);
unsafe extern "C" fn fopen(path: *const c_char, mode: *const c_char) -> *mut libc::FILE {
    // SAFETY: path and mode are valid C string pointers provided by the caller of the interposed function
    unsafe { handle_open(fspy_nostd::CStr::from_ptr(path.cast()), ModeStr(mode)) };
    // SAFETY: calling the original libc fopen() with the same arguments forwarded from the interposed function
    unsafe { fopen::original()(path, mode) }
}

intercept!(freopen(64): unsafe extern "C" fn(path: *const c_char, mode: *const c_char, stream: *mut FILE) -> *mut FILE);
unsafe extern "C" fn freopen(
    path: *const c_char,
    mode: *const c_char,
    stream: *mut FILE,
) -> *mut FILE {
    // SAFETY: path and mode are valid C string pointers provided by the caller of the interposed function
    unsafe { handle_open(fspy_nostd::CStr::from_ptr(path.cast()), ModeStr(mode)) };
    // SAFETY: calling the original libc freopen() with the same arguments forwarded from the interposed function
    unsafe { freopen::original()(path, mode, stream) }
}
