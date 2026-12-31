use core::{mem::MaybeUninit, slice};

use crate::{
    BorrowedFd, CStr, CWD, Error, Fat, OwnedFd, Result, Thin,
    fs::{AccessFlags, AtFlags, Mode, OFlags, Stat},
};

// Darwin UAPI `MAXPATHLEN`.
pub(super) const PATH_MAX: usize = 1024;
const _: () = assert!(libc::PATH_MAX == 1024);
pub(super) const O_RDONLY: u32 = libc::O_RDONLY.cast_unsigned();
pub(super) const O_RDWR: u32 = libc::O_RDWR.cast_unsigned();
pub(super) const O_CREAT: u32 = libc::O_CREAT.cast_unsigned();
pub(super) const O_EXCL: u32 = libc::O_EXCL.cast_unsigned();
pub(super) const O_CLOEXEC: u32 = libc::O_CLOEXEC.cast_unsigned();
pub(super) const O_SEARCH: u32 = libc::O_SEARCH.cast_unsigned();
pub(super) const O_NONBLOCK: u32 = libc::O_NONBLOCK.cast_unsigned();
pub(super) const O_NOFOLLOW: u32 = libc::O_NOFOLLOW.cast_unsigned();
pub(super) const AT_REMOVEDIR: u32 = libc::AT_REMOVEDIR.cast_unsigned();
pub(super) const X_OK: u32 = libc::X_OK.cast_unsigned();
pub(super) type ModeBits = libc::mode_t;
pub(super) const S_IRUSR: ModeBits = libc::S_IRUSR;
pub(super) const S_IWUSR: ModeBits = libc::S_IWUSR;

#[expect(clippy::needless_pass_by_value, reason = "CStr is a borrowed value type")]
pub(super) fn faccessat<R>(
    dirfd: BorrowedFd<'_>,
    path: CStr<'_, R>,
    mode: AccessFlags,
) -> Result<()> {
    // SAFETY: `dirfd` remains borrowed and `path` is NUL-terminated for the
    // call.
    let result = unsafe {
        libc::faccessat(dirfd.as_raw_fd(), path.as_ptr().cast(), mode.bits().cast_signed(), 0)
    };
    if result == -1 { Err(Error::last_os_error()) } else { Ok(()) }
}

#[expect(clippy::needless_pass_by_value, reason = "CStr is a borrowed value type")]
pub(super) fn openat<R>(
    dirfd: BorrowedFd<'_>,
    path: CStr<'_, R>,
    flags: OFlags,
    mode: Mode,
) -> Result<OwnedFd> {
    // SAFETY: `dirfd` remains borrowed, `path` is NUL-terminated for the call,
    // and variadic arguments use their promoted C types.
    let fd = unsafe {
        libc::openat(
            dirfd.as_raw_fd(),
            path.as_ptr().cast(),
            flags.bits().cast_signed(),
            libc::c_uint::from(mode.bits()),
        )
    };
    if fd == -1 {
        return Err(Error::last_os_error());
    }

    // SAFETY: ownership of the newly opened descriptor transfers here.
    Ok(unsafe { OwnedFd::from_raw_fd(fd) })
}

#[expect(clippy::needless_pass_by_value, reason = "CStr is a borrowed value type")]
pub(super) fn unlinkat<R>(dirfd: BorrowedFd<'_>, path: CStr<'_, R>, flags: AtFlags) -> Result<()> {
    // SAFETY: `dirfd` remains borrowed and `path` is NUL-terminated for the
    // call.
    let result = unsafe {
        libc::unlinkat(dirfd.as_raw_fd(), path.as_ptr().cast(), flags.bits().cast_signed())
    };
    if result == -1 { Err(Error::last_os_error()) } else { Ok(()) }
}

pub(super) fn fstat(fd: BorrowedFd<'_>) -> Result<Stat> {
    let mut raw = core::mem::MaybeUninit::<libc::stat>::zeroed();
    // SAFETY: `fd` remains borrowed and `raw` is writable for the call.
    if unsafe { libc::fstat(fd.as_raw_fd(), raw.as_mut_ptr()) } == -1 {
        return Err(Error::last_os_error());
    }
    // SAFETY: a successful `fstat` initialized the complete structure.
    Ok(from_raw_stat(&unsafe { raw.assume_init() }))
}

/// Returns the size, kind and last change of the file at `path`, following
/// links.
///
/// Available on macOS.
///
/// # Errors
///
/// Returns the error from `stat(2)`.
#[expect(clippy::needless_pass_by_value, reason = "CStr is a borrowed value type")]
pub fn stat<R>(path: CStr<'_, R>) -> Result<Stat> {
    let mut raw = core::mem::MaybeUninit::<libc::stat>::zeroed();
    // SAFETY: `path` is NUL-terminated and `raw` is writable for the call.
    if unsafe { libc::stat(path.as_ptr().cast(), raw.as_mut_ptr()) } == -1 {
        return Err(Error::last_os_error());
    }
    // SAFETY: a successful `stat` initialized the complete structure.
    Ok(from_raw_stat(&unsafe { raw.assume_init() }))
}

fn from_raw_stat(raw: &libc::stat) -> Stat {
    let file_type = raw.st_mode & libc::S_IFMT;
    Stat {
        st_size: raw.st_size,
        is_file: file_type == libc::S_IFREG,
        is_dir: file_type == libc::S_IFDIR,
        changed: Stat::changed_from(raw.st_ctime, raw.st_ctime_nsec),
    }
}

pub(super) fn ftruncate(fd: BorrowedFd<'_>, len: u64) -> Result<()> {
    let len = i64::try_from(len).map_err(|_| Error::OVERFLOW)?;
    // SAFETY: `fd` remains borrowed and the length is passed by value.
    if unsafe { libc::ftruncate(fd.as_raw_fd(), len) } == -1 {
        Err(Error::last_os_error())
    } else {
        Ok(())
    }
}

/// Returns which of the permissions in [`AccessFlags`] the process has for an
/// open file.
///
/// Like `access(2)`, this takes ACLs and `noexec` mounts into account, but it
/// uses the effective user and group IDs. It calls `fgetattrlist` with
/// `ATTR_CMN_USERACCESS`.
///
/// Available on macOS.
///
/// # Errors
///
/// Returns the error from `fgetattrlist(2)`.
pub fn fgetattrlist_user_access(fd: BorrowedFd<'_>) -> Result<AccessFlags> {
    /// The buffer `fgetattrlist` fills: its length, then the attribute.
    #[repr(C)]
    struct UserAccess {
        length: u32,
        access: u32,
    }
    let mut attributes = libc::attrlist {
        bitmapcount: libc::ATTR_BIT_MAP_COUNT,
        reserved: 0,
        commonattr: libc::ATTR_CMN_USERACCESS,
        volattr: 0,
        dirattr: 0,
        fileattr: 0,
        forkattr: 0,
    };
    let mut buf = MaybeUninit::<UserAccess>::zeroed();
    // SAFETY: `fd` remains borrowed, and `attributes` and `buf` are writable
    // for the call, `buf` for its whole size.
    let result = unsafe {
        libc::fgetattrlist(
            fd.as_raw_fd(),
            (&raw mut attributes).cast(),
            buf.as_mut_ptr().cast(),
            size_of::<UserAccess>(),
            0,
        )
    };
    if result == -1 {
        return Err(Error::last_os_error());
    }
    // SAFETY: the buffer started zeroed, and the call wrote both fields.
    let access = unsafe { buf.assume_init() }.access;
    Ok(AccessFlags::from_bits_truncate(access))
}

/// Writes the path of an open file to the start of `buf` and returns it, using
/// `fcntl` with `F_GETPATH`.
///
/// If the file was removed, this is the path it had before. The system doesn't
/// return the length, so the result is a [`Thin`] string.
///
/// Available on macOS.
///
/// # Errors
///
/// Returns the error from `fcntl(2)`.
pub fn fcntl_getpath<'buf>(
    fd: BorrowedFd<'_>,
    buf: &'buf mut [MaybeUninit<u8>; PATH_MAX],
) -> Result<CStr<'buf, Thin>> {
    // SAFETY: `fd` remains borrowed and `buf` has the `MAXPATHLEN` storage
    // required by `F_GETPATH`.
    let result = unsafe {
        libc::fcntl(fd.as_raw_fd(), libc::F_GETPATH, buf.as_mut_ptr().cast::<libc::c_char>())
    };
    if result == -1 {
        return Err(Error::last_os_error());
    }

    // SAFETY: `F_GETPATH` wrote a NUL-terminated pathname into `buf`.
    Ok(unsafe { CStr::from_ptr(buf.as_ptr().cast()) })
}

pub(super) fn getcwd(buf: &mut [MaybeUninit<u8>]) -> Result<CStr<'_, Fat>> {
    let (chunks, remainder) = buf.as_chunks_mut::<PATH_MAX>();
    let Some(full) = chunks.first_mut() else {
        return getcwd_small(remainder);
    };
    getcwd_full(full)
}

// Keep the `PATH_MAX` scratch storage in a separate stack frame so the
// large-buffer path does not reserve it. `inline(never)` preserves that
// conditional stack allocation after optimization.
#[inline(never)]
fn getcwd_small(buf: &mut [MaybeUninit<u8>]) -> Result<CStr<'_, Fat>> {
    let mut scratch = [MaybeUninit::uninit(); PATH_MAX];
    let initialized = getcwd_full(&mut scratch)?.len_with_nul();
    let buf = buf.get_mut(..initialized).ok_or(Error::RANGE)?;

    buf.copy_from_slice(&scratch[..initialized]);
    // SAFETY: `getcwd_full` initialized this copied C string prefix.
    let bytes = unsafe { slice::from_raw_parts(buf.as_ptr().cast(), buf.len()) };
    // SAFETY: upheld by the initialized prefix above.
    Ok(unsafe { CStr::from_units_with_nul_unchecked(bytes) })
}

/// The allocation-free fast path from Apple's [`getcwd`]: ask an open `.`
/// descriptor for its path.
///
/// `F_GETPATH` can return the path of a directory that has since been renamed
/// or removed. libSystem checks for that by comparing a `stat` of the path with
/// the descriptor, and if they differ, walks up through `..` instead. This does
/// neither. Without the walk, the check could only replace an old path with an
/// error. fspy uses the result to record which files a process accessed, and an
/// old path loses less than no path.
///
/// libSystem opens `.` for reading, and walks up if that isn't permitted. This
/// opens it for searching, which relative paths need anyway.
///
/// [`getcwd`]: https://github.com/apple-oss-distributions/Libc/blob/Libc-1752.120.2/gen/FreeBSD/getcwd.c#L62-L138
fn getcwd_full(buf: &mut [MaybeUninit<u8>; PATH_MAX]) -> Result<CStr<'_, Fat>> {
    // SAFETY: the byte string contains one trailing NUL.
    let dot_path = unsafe { CStr::<Fat>::from_units_with_nul_unchecked(b".\0") };
    let fd = openat(CWD, dot_path, OFlags::SEARCH | OFlags::CLOEXEC, Mode::empty())?;

    let path = fcntl_getpath(fd.as_fd(), buf)?;
    drop(fd);

    // `F_GETPATH` returns no length, so count the result before handing it
    // back with its length retained.
    Ok(path.count())
}
