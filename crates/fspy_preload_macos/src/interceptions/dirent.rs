use fspy_nostd::BorrowedFd;
use fspy_protocol::access::AccessMode;
use libc::{DIR, c_char, c_int, c_long, c_void};

use crate::{client::handle_open, macros::intercept};

intercept!(scandir(64): unsafe extern "C" fn (
    dirname: *const c_char,
    namelist: *mut c_void,
    select: *const c_void,
    compar: *const c_void,
) -> c_int);
unsafe extern "C" fn scandir(
    dirname: *const c_char,
    namelist: *mut c_void,
    select: *const c_void,
    compar: *const c_void,
) -> c_int {
    // SAFETY: dirname is null or a valid C string pointer provided by the caller of the interposed function
    unsafe { handle_open(fspy_nostd::CStr::try_from_ptr(dirname.cast()), AccessMode::ReadDir) }
    // SAFETY: calling the original libc scandir() with the same arguments forwarded from the interposed function
    unsafe { scandir::original()(dirname, namelist, select, compar) }
}

#[cfg(target_os = "macos")]
mod macos_only {
    use super::{AccessMode, BorrowedFd, c_char, c_int, c_void, handle_open, intercept};

    intercept!(scandir_b: unsafe extern "C" fn (
        dirname: *const c_char,
        namelist: *mut c_void,
        select: *const c_void,
        compar: *const c_void,
    ) -> c_int);
    unsafe extern "C" fn scandir_b(
        dirname: *const c_char,
        namelist: *mut c_void,
        select: *const c_void,
        compar: *const c_void,
    ) -> c_int {
        // SAFETY: dirname is null or a valid C string pointer provided by the caller of the interposed function
        unsafe { handle_open(fspy_nostd::CStr::try_from_ptr(dirname.cast()), AccessMode::ReadDir) };
        // SAFETY: calling the original libc scandir_b() with the same arguments forwarded from the interposed function
        unsafe { scandir_b::original()(dirname, namelist, select, compar) }
    }

    intercept!(__getdirentries64: unsafe extern "C" fn(c_int, *mut u8, usize, *mut i64) -> isize);
    unsafe extern "C" fn __getdirentries64(
        fd: c_int,
        buf: *mut u8,
        buf_len: usize,
        basep: *mut i64,
    ) -> isize {
        // SAFETY: fd is -1 or a valid file descriptor provided by the caller of __getdirentries64
        unsafe { handle_open(BorrowedFd::try_borrow_raw(fd), AccessMode::ReadDir) };
        // SAFETY: calling the original libc __getdirentries64() with the same arguments forwarded from the interposed function
        unsafe { __getdirentries64::original()(fd, buf, buf_len, basep) }
    }
}

intercept!(getdirentries(64): unsafe extern "C" fn (fd: c_int, buf: *mut c_char, nbytes: c_int, basep: *mut c_long) -> c_int);
unsafe extern "C" fn getdirentries(
    fd: c_int,
    buf: *mut c_char,
    nbytes: c_int,
    basep: *mut c_long,
) -> c_int {
    // SAFETY: fd is -1 or a valid file descriptor provided by the caller of the interposed function
    unsafe { handle_open(BorrowedFd::try_borrow_raw(fd), AccessMode::ReadDir) };
    // SAFETY: calling the original libc getdirentries() with the same arguments forwarded from the interposed function
    unsafe { getdirentries::original()(fd, buf, nbytes, basep) }
}

intercept!(fdopendir(64): unsafe extern "C" fn (fd: c_int) -> *mut DIR);
unsafe extern "C" fn fdopendir(fd: c_int) -> *mut DIR {
    // SAFETY: fd is -1 or a valid file descriptor provided by the caller of the interposed function
    unsafe { handle_open(BorrowedFd::try_borrow_raw(fd), AccessMode::ReadDir) };
    // SAFETY: calling the original libc fdopendir() with the same arguments forwarded from the interposed function
    unsafe { fdopendir::original()(fd) }
}

intercept!(opendir(64): unsafe extern "C" fn (*const c_char) -> *mut DIR);
unsafe extern "C" fn opendir(dir_name: *const c_char) -> *mut DIR {
    // SAFETY: dir_name is null or a valid C string pointer provided by the caller of the interposed function
    unsafe { handle_open(fspy_nostd::CStr::try_from_ptr(dir_name.cast()), AccessMode::ReadDir) };
    // SAFETY: calling the original libc opendir() with the same arguments forwarded from the interposed function
    unsafe { opendir::original()(dir_name) }
}
