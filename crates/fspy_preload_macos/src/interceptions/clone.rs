//! macOS's `clonefile(2)` calls, which copy a file, or a whole folder, to a
//! new path without opening either: `std::fs::copy` clones with
//! `fclonefileat`, and `copyfile(3)` with `clonefileat` when asked to clone.
//! The copy is recorded before the call, so a failed call is recorded too.

use fspy_os::BorrowedFd;
use libc::{c_char, c_int};

use crate::{
    client::{convert::PathAt, handle_copy},
    macros::intercept,
};

intercept!(clonefile: unsafe extern "C" fn(src: *const c_char, dst: *const c_char, flags: u32) -> c_int);
unsafe extern "C" fn clonefile(src: *const c_char, dst: *const c_char, flags: u32) -> c_int {
    // SAFETY: src and dst are each null or a valid C string pointer provided by the caller of the interposed function
    unsafe {
        handle_copy(
            fspy_os::CStr::try_from_ptr(src.cast()),
            fspy_os::CStr::try_from_ptr(dst.cast()),
        );
    }
    // SAFETY: calling the original libc clonefile() with the same arguments forwarded from the interposed function
    unsafe { clonefile::original()(src, dst, flags) }
}

intercept!(clonefileat: unsafe extern "C" fn(src_dirfd: c_int, src: *const c_char, dst_dirfd: c_int, dst: *const c_char, flags: u32) -> c_int);
unsafe extern "C" fn clonefileat(
    src_dirfd: c_int,
    src: *const c_char,
    dst_dirfd: c_int,
    dst: *const c_char,
    flags: u32,
) -> c_int {
    // SAFETY: each descriptor is -1 or a valid file descriptor, and src and dst are each null or a valid C string, provided by the caller of the interposed function
    unsafe { handle_copy(PathAt::borrow_raw(src_dirfd, src), PathAt::borrow_raw(dst_dirfd, dst)) };
    // SAFETY: calling the original libc clonefileat() with the same arguments forwarded from the interposed function
    unsafe { clonefileat::original()(src_dirfd, src, dst_dirfd, dst, flags) }
}

intercept!(fclonefileat: unsafe extern "C" fn(srcfd: c_int, dst_dirfd: c_int, dst: *const c_char, flags: u32) -> c_int);
unsafe extern "C" fn fclonefileat(
    srcfd: c_int,
    dst_dirfd: c_int,
    dst: *const c_char,
    flags: u32,
) -> c_int {
    // SAFETY: each descriptor is -1 or a valid file descriptor, and dst is null or a valid C string, provided by the caller of the interposed function
    unsafe { handle_copy(BorrowedFd::try_borrow_raw(srcfd), PathAt::borrow_raw(dst_dirfd, dst)) };
    // SAFETY: calling the original libc fclonefileat() with the same arguments forwarded from the interposed function
    unsafe { fclonefileat::original()(srcfd, dst_dirfd, dst, flags) }
}
