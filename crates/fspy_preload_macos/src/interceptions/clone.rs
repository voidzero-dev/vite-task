//! macOS's `clonefile(2)` calls, which copy a file, or a whole folder, to a
//! new path without opening either: `std::fs::copy` clones with
//! `fclonefileat`, and `copyfile(3)` with `clonefileat` when asked to clone.
//! The paths are recorded before the call, so a failed call is recorded too.
//! A clone of a file is a read of the source and a write to the destination.
//! A clone of a folder puts a whole folder at the destination, as a rename
//! does, so the destination is recorded as a rename target, and the source
//! as a read of the folder's entries. The files under the source folder get
//! no record.

use std::mem::MaybeUninit;

use fspy_os::BorrowedFd;
use fspy_protocol::access::AccessMode;
use libc::{c_char, c_int};

use crate::{
    client::{convert::PathAt, handle_open},
    macros::intercept,
};

/// `CLONE_NOFOLLOW` from `<sys/clonefile.h>`: clone a symlink, not what it
/// names.
const CLONE_NOFOLLOW: u32 = 0x0001;

/// How to record a clone's source and its destination, by whether the
/// source is a folder.
const fn access_modes(source_is_folder: bool) -> (AccessMode, AccessMode) {
    if source_is_folder {
        (AccessMode::ReadDir, AccessMode::RenameTarget)
    } else {
        (AccessMode::Read, AccessMode::Write)
    }
}

/// Whether a stat that returned `result` found a folder.
const fn is_folder(result: c_int, stat: &MaybeUninit<libc::stat>) -> bool {
    // SAFETY: a stat that returned 0 filled the struct in.
    result == 0 && unsafe { stat.assume_init_ref() }.st_mode & libc::S_IFMT == libc::S_IFDIR
}

/// Whether a clone with `flags` of `src`, relative to `src_dirfd`, is a
/// clone of a folder. A source that can't be checked counts as a file.
///
/// # Safety
///
/// `src` must be null or point to a valid NUL-terminated string.
unsafe fn is_folder_at(src_dirfd: c_int, src: *const c_char, flags: u32) -> bool {
    let mut stat = MaybeUninit::uninit();
    let stat_flags = if flags & CLONE_NOFOLLOW == 0 { 0 } else { libc::AT_SYMLINK_NOFOLLOW };
    // SAFETY: src is null, which fails the call, or a valid C string, and the struct is there to fill in.
    let result = unsafe { libc::fstatat(src_dirfd, src, stat.as_mut_ptr(), stat_flags) };
    is_folder(result, &stat)
}

intercept!(clonefile: unsafe extern "C" fn(src: *const c_char, dst: *const c_char, flags: u32) -> c_int);
unsafe extern "C" fn clonefile(src: *const c_char, dst: *const c_char, flags: u32) -> c_int {
    // SAFETY: src and dst are each null or a valid C string pointer provided by the caller of the interposed function
    unsafe {
        let (src_mode, dst_mode) = access_modes(is_folder_at(libc::AT_FDCWD, src, flags));
        handle_open(fspy_os::CStr::try_from_ptr(src.cast()), src_mode);
        handle_open(fspy_os::CStr::try_from_ptr(dst.cast()), dst_mode);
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
    unsafe {
        let (src_mode, dst_mode) = access_modes(is_folder_at(src_dirfd, src, flags));
        handle_open(PathAt::borrow_raw(src_dirfd, src), src_mode);
        handle_open(PathAt::borrow_raw(dst_dirfd, dst), dst_mode);
    }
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
    let mut stat = MaybeUninit::uninit();
    // SAFETY: the struct is there to fill in; a bad descriptor fails the call.
    let result = unsafe { libc::fstat(srcfd, stat.as_mut_ptr()) };
    let (src_mode, dst_mode) = access_modes(is_folder(result, &stat));
    // SAFETY: each descriptor is -1 or a valid file descriptor, and dst is null or a valid C string, provided by the caller of the interposed function
    unsafe {
        handle_open(BorrowedFd::try_borrow_raw(srcfd), src_mode);
        handle_open(PathAt::borrow_raw(dst_dirfd, dst), dst_mode);
    }
    // SAFETY: calling the original libc fclonefileat() with the same arguments forwarded from the interposed function
    unsafe { fclonefileat::original()(srcfd, dst_dirfd, dst, flags) }
}
