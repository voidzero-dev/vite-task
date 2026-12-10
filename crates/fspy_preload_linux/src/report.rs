//! Reports the paths that trapped file-system syscalls access.

use core::ptr::with_exposed_provenance;

use allocator_api2::{alloc::Allocator, vec::Vec};
use fspy_nostd::{CStr, CWD, Thin};
use fspy_nostd_alloc::{CString, pooled_bump};
use fspy_shared::ipc::{AccessMode, IpcPath};
use linux_raw_sys::general::{AT_FDCWD, O_ACCMODE, O_RDWR, O_WRONLY, open_how};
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
    const PREFIX: &[u8] = b"/proc/self/fd/";

    if fd == AT_FDCWD {
        return fspy_nostd_alloc::fs::getcwd(allocator).ok().map(CString::into_units);
    }
    let mut digits = itoa::Buffer::new();
    let digits = digits.format(fd).as_bytes();
    let mut link = [0u8; PREFIX.len() + <i32 as itoa::Integer>::MAX_STR_LEN + 1];
    link[..PREFIX.len()].copy_from_slice(PREFIX);
    link[PREFIX.len()..][..digits.len()].copy_from_slice(digits);
    // SAFETY: the zeroed buffer NUL-terminates the link path, and lives for
    // the call.
    let link = unsafe { CStr::<Thin>::from_ptr(link.as_ptr()) };
    fspy_nostd_alloc::fs::readlinkat(allocator, CWD, link).ok()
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

/// Reports `path`, resolved against `dirfd` if relative. An empty path
/// stands for `dirfd` itself.
pub fn path_bytes_at(dirfd: i32, path: &[u8], mode: AccessMode) {
    if path.starts_with(b"/") {
        send(mode, path);
    } else if let Some(path) = join_at(pooled_bump(), dirfd, path) {
        send(mode, &path);
    }
}

fn path_at(dirfd: i32, path: usize, mode: AccessMode) {
    if path == 0 {
        return;
    }
    // SAFETY: the traced program passed `path` to the kernel as a C string.
    let path = unsafe { CStr::<Thin>::from_ptr(with_exposed_provenance(path)) }.count();
    path_bytes_at(dirfd, path.as_units(), mode);
}

fn send(mode: AccessMode, path: &[u8]) {
    if path.starts_with(b"/dev/") || path.starts_with(b"/proc/") || path.starts_with(b"/sys/") {
        return;
    }
    if let Some(sender) = &runtime().sender {
        sender.send(&mode.with_path(IpcPath::from_bytes(path)));
    }
}

const fn open_mode(flags: u32) -> AccessMode {
    match flags & O_ACCMODE {
        O_RDWR => AccessMode::ReadWrite,
        O_WRONLY => AccessMode::Write,
        _ => AccessMode::Read,
    }
}

/// Reports the access of a trapped file-system syscall other than exec.
pub fn syscall(sysno: Sysno, args: [usize; 6]) {
    let dirfd = |index: usize| arg_i32(args[index]);
    match sysno {
        #[cfg(target_arch = "x86_64")]
        Sysno::open => path_at(AT_FDCWD, args[0], open_mode(arg_u32(args[1]))),
        Sysno::openat => path_at(dirfd(0), args[1], open_mode(arg_u32(args[2]))),
        Sysno::openat2 => {
            let flags = if args[2] == 0 {
                0
            } else {
                let how = with_exposed_provenance::<open_how>(args[2]);
                // SAFETY: the traced program passed `open_how` to the kernel.
                unsafe { (&raw const (*how).flags).read_unaligned() }
            };
            let flags = u32::try_from(flags).unwrap_or(O_RDWR);
            path_at(dirfd(0), args[1], open_mode(flags));
        }
        #[cfg(target_arch = "x86_64")]
        Sysno::creat => path_at(AT_FDCWD, args[0], AccessMode::Write),
        #[cfg(target_arch = "x86_64")]
        Sysno::getdents => path_bytes_at(dirfd(0), b"", AccessMode::ReadDir),
        Sysno::getdents64 => path_bytes_at(dirfd(0), b"", AccessMode::ReadDir),
        #[cfg(target_arch = "x86_64")]
        Sysno::stat | Sysno::lstat | Sysno::access => path_at(AT_FDCWD, args[0], AccessMode::Read),
        #[cfg(target_arch = "x86_64")]
        Sysno::newfstatat => path_at(dirfd(0), args[1], AccessMode::Read),
        #[cfg(target_arch = "aarch64")]
        Sysno::fstatat => path_at(dirfd(0), args[1], AccessMode::Read),
        Sysno::statx | Sysno::faccessat | Sysno::faccessat2 => {
            path_at(dirfd(0), args[1], AccessMode::Read);
        }
        #[cfg(target_arch = "x86_64")]
        Sysno::mkdir => path_at(AT_FDCWD, args[0], AccessMode::Mkdir),
        Sysno::mkdirat => path_at(dirfd(0), args[1], AccessMode::Mkdir),
        #[cfg(target_arch = "x86_64")]
        Sysno::rename => path_at(AT_FDCWD, args[1], AccessMode::RenameTarget),
        Sysno::renameat | Sysno::renameat2 => {
            path_at(dirfd(2), args[3], AccessMode::RenameTarget);
        }
        #[cfg(target_arch = "x86_64")]
        Sysno::link | Sysno::symlink => path_at(AT_FDCWD, args[1], AccessMode::Write),
        Sysno::linkat => path_at(dirfd(2), args[3], AccessMode::Write),
        Sysno::symlinkat => path_at(dirfd(1), args[2], AccessMode::Write),
        _ => {}
    }
}
