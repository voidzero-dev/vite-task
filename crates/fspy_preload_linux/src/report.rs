//! Reports the paths that trapped file-system syscalls access.

use alloc::vec::Vec;
use core::{alloc::Allocator, ptr::with_exposed_provenance};

use fspy_os::{BorrowedFd, CStr, Thin, pooled_bump};
use fspy_protocol::access::{AccessMode, Path, PathAccess};
#[cfg(target_arch = "x86_64")]
use linux_raw_sys::general::AT_FDCWD;
use linux_raw_sys::general::{O_ACCMODE, O_PATH, O_RDWR, O_WRONLY, open_how};
use syscalls::Sysno;

use crate::launcher::runtime;

#[expect(
    clippy::cast_possible_truncation,
    clippy::cast_possible_wrap,
    reason = "file descriptors and flags are 32-bit"
)]
pub const fn arg_i32(value: usize) -> i32 {
    value as i32
}

#[expect(clippy::cast_possible_truncation, reason = "flags are 32-bit")]
pub const fn arg_u32(value: usize) -> u32 {
    value as u32
}

/// Returns the path `fd` refers to, or the current directory for
/// `AT_FDCWD`. `None` if `fd` is not open.
pub fn fd_path<A: Allocator>(allocator: A, fd: i32) -> Option<Vec<u8, A>> {
    // SAFETY: a descriptor that isn't open only fails the lookup.
    let fd = unsafe { BorrowedFd::try_borrow_raw(fd) }?;
    fspy_os::fs::fd_path_in(fd, allocator).ok()
}

/// Joins `path` onto the path of `dirfd`, as the kernel resolves a relative
/// path. `None` if `dirfd` is not open.
pub fn join_at<A: Allocator>(allocator: A, dirfd: i32, path: &[u8]) -> Option<Vec<u8, A>> {
    let mut joined = fd_path(allocator, dirfd)?;
    if !path.is_empty() {
        if !joined.ends_with(b"/") {
            joined.push(b'/');
        }
        joined.extend_from_slice(path);
    }
    Some(joined)
}

/// Resolves `path` against `dirfd` if relative, in `allocator`. An empty path
/// stands for `dirfd` itself. `None` if `dirfd` is needed and not open.
fn absolute_at<'a, A: Allocator>(allocator: &'a A, dirfd: i32, path: &'a [u8]) -> Option<&'a [u8]> {
    if path.starts_with(b"/") {
        Some(path)
    } else {
        join_at(allocator, dirfd, path).map(|path| &*path.leak())
    }
}

/// Reports `path`, resolved against `dirfd` if relative, in `allocator`. An
/// empty path stands for `dirfd` itself.
fn path_bytes_at<A: Allocator>(allocator: &A, dirfd: i32, path: &[u8], mode: AccessMode) {
    if let Some(path) = absolute_at(allocator, dirfd, path) {
        send(mode, path);
    }
}

/// The path at `path`, or `None` if it is NULL.
///
/// # Safety
///
/// `path` must be NULL or a C string that outlives the returned path.
unsafe fn path_bytes<'a>(path: usize) -> Option<&'a [u8]> {
    if path == 0 {
        return None;
    }
    // SAFETY: the caller passes `path` as a C string.
    Some(unsafe { CStr::<Thin>::from_ptr(with_exposed_provenance(path)) }.count().as_units())
}

/// Reports the path at `path`, resolved against `dirfd` if relative, in
/// `allocator`.
///
/// # Safety
///
/// `path` must be NULL or a C string.
unsafe fn path_at<A: Allocator>(allocator: &A, dirfd: i32, path: usize, mode: AccessMode) {
    // SAFETY: the caller passes `path` as NULL or a C string.
    if let Some(path) = unsafe { path_bytes(path) } {
        path_bytes_at(allocator, dirfd, path, mode);
    }
}

/// Reports a move from the path at `source` to the one at `target`, each
/// resolved against its own descriptor if relative, in `allocator`. A target
/// that can't be resolved is not reported. A source that can't be is reported
/// as empty, so the target still is.
///
/// # Safety
///
/// `source` and `target` must each be NULL or a C string.
unsafe fn move_at<A: Allocator>(
    allocator: &A,
    source_dirfd: i32,
    source: usize,
    target_dirfd: i32,
    target: usize,
) {
    // SAFETY: the caller passes `target` as NULL or a C string.
    let target = unsafe { path_bytes(target) };
    let Some(target) = target.and_then(|path| absolute_at(allocator, target_dirfd, path)) else {
        return;
    };
    if is_kernel_path(target) {
        return;
    }
    // SAFETY: the caller passes `source` as NULL or a C string.
    let source = unsafe { path_bytes(source) };
    let source = source.and_then(|path| absolute_at(allocator, source_dirfd, path));
    runtime().sender.send(&PathAccess::Move {
        source: Path::from_bytes(source.unwrap_or_default()),
        target: Path::from_bytes(target),
    });
}

/// Whether the absolute `path` is in a file system the kernel makes up, whose
/// files aren't reported.
fn is_kernel_path(path: &[u8]) -> bool {
    path.starts_with(b"/dev/") || path.starts_with(b"/proc/") || path.starts_with(b"/sys/")
}

/// Reports the absolute `path`.
pub fn send(mode: AccessMode, path: &[u8]) {
    if !is_kernel_path(path) {
        runtime().sender.send(&mode.with_path(Path::from_bytes(path)));
    }
}

const fn open_mode(flags: u32) -> AccessMode {
    // An `O_PATH` open only looks the file up, like `stat`, and the kernel
    // ignores its access mode.
    if flags & O_PATH != 0 {
        return AccessMode::Read;
    }
    match flags & O_ACCMODE {
        O_RDWR => AccessMode::ReadWrite,
        O_WRONLY => AccessMode::Write,
        _ => AccessMode::Read,
    }
}

/// The mode of reading the entries of the folder open at `fd`.
fn read_dir_mode(fd: i32) -> AccessMode {
    // SAFETY: a descriptor that isn't open only fails the call.
    let changed = unsafe { BorrowedFd::try_borrow_raw(fd) }
        .and_then(|fd| fspy_os::fs::fstat(fd).ok())
        .map(|stat| stat.changed);
    AccessMode::ReadDir { changed }
}

/// Reports the access of a trapped file-system syscall other than exec.
///
/// # Safety
///
/// `args` must be the arguments the traced program passed for `sysno`.
pub unsafe fn syscall(sysno: Sysno, args: [usize; 6]) {
    #[expect(clippy::disallowed_methods, reason = "the interception's one bump")]
    let bump = pooled_bump();
    let dirfd = |index: usize| arg_i32(args[index]);
    let (dir, path, mode) = match sysno {
        #[cfg(target_arch = "x86_64")]
        Sysno::open => (AT_FDCWD, args[0], open_mode(arg_u32(args[1]))),
        Sysno::openat => (dirfd(0), args[1], open_mode(arg_u32(args[2]))),
        Sysno::openat2 => {
            let flags = if args[2] == 0 {
                0
            } else {
                let how = with_exposed_provenance::<open_how>(args[2]);
                // SAFETY: the caller passes `openat2`'s `open_how`.
                unsafe { (&raw const (*how).flags).read_unaligned() }
            };
            let flags = u32::try_from(flags).unwrap_or(O_RDWR);
            (dirfd(0), args[1], open_mode(flags))
        }
        #[cfg(target_arch = "x86_64")]
        Sysno::creat => (AT_FDCWD, args[0], AccessMode::Write),
        #[cfg(target_arch = "x86_64")]
        Sysno::getdents => {
            path_bytes_at(&bump, dirfd(0), b"", read_dir_mode(dirfd(0)));
            return;
        }
        Sysno::getdents64 => {
            path_bytes_at(&bump, dirfd(0), b"", read_dir_mode(dirfd(0)));
            return;
        }
        #[cfg(target_arch = "x86_64")]
        Sysno::stat | Sysno::lstat | Sysno::access => (AT_FDCWD, args[0], AccessMode::Read),
        #[cfg(target_arch = "x86_64")]
        Sysno::newfstatat => (dirfd(0), args[1], AccessMode::Read),
        #[cfg(target_arch = "aarch64")]
        Sysno::fstatat => (dirfd(0), args[1], AccessMode::Read),
        Sysno::statx | Sysno::faccessat | Sysno::faccessat2 => {
            (dirfd(0), args[1], AccessMode::Read)
        }
        #[cfg(target_arch = "x86_64")]
        Sysno::mkdir => (AT_FDCWD, args[0], AccessMode::Mkdir),
        Sysno::mkdirat => (dirfd(0), args[1], AccessMode::Mkdir),
        #[cfg(target_arch = "x86_64")]
        Sysno::rename => {
            // SAFETY: as for `path_at` below.
            unsafe { move_at(&bump, AT_FDCWD, args[0], AT_FDCWD, args[1]) };
            return;
        }
        Sysno::renameat | Sysno::renameat2 => {
            // SAFETY: as for `path_at` below.
            unsafe { move_at(&bump, dirfd(0), args[1], dirfd(2), args[3]) };
            return;
        }
        #[cfg(target_arch = "x86_64")]
        Sysno::link | Sysno::symlink => (AT_FDCWD, args[1], AccessMode::Write),
        Sysno::linkat => (dirfd(2), args[3], AccessMode::Write),
        Sysno::symlinkat => (dirfd(1), args[2], AccessMode::Write),
        _ => return,
    };
    // SAFETY: the caller passes the traced program's arguments, so `path` is
    // NULL or a C string.
    unsafe { path_at(&bump, dir, path, mode) };
}
