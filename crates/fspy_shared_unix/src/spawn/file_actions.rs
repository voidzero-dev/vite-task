//! Reads the directory changes recorded in a macOS `posix_spawn_file_actions_t`.
//!
//! When `posix_spawn` runs `file_actions`, the kernel applies `PSFA_CHDIR` and
//! `PSFA_FCHDIR` before looking up a relative program or `#!` interpreter.
//! libSystem exposes no public getter for `posix_spawn_file_actions_t`, so we
//! read XNU's `struct _posix_spawn_file_actions` (the syscall ABI in
//! `bsd/sys/spawn_internal.h` passed verbatim to `SYS_posix_spawn`) directly,
//! after verifying its layout once at startup via [`verify_file_actions_layout`].
//!
//! Reading the action array directly handles both the deprecated `_np` APIs and
//! macOS 26's POSIX.1-2024 `posix_spawn_file_actions_addchdir` / `addfchdir`
//! without weak-linking or a global side-table, works even when the opaque
//! pointer is moved by value, needs no locks or allocations, and replays every
//! directory change in XNU's exact order.
//!
//! Limitation: `posix_spawnattr_t` (for example `POSIX_SPAWN_RESETIDS`) is not
//! inspected, so program lookup always uses the caller's effective credentials,
//! matching how `fspy_exec` resolves execs elsewhere on macOS.

use core::{
    ffi::{c_int, c_void},
    mem::{ManuallyDrop, MaybeUninit, align_of, offset_of, size_of},
    slice,
};

use fspy_nostd::{
    BorrowedFd, CStr, CWD, Error, Fat, OwnedFd, Result,
    fs::{AccessFlags, Mode, OFlags, PATH_MAX, fgetattrlist_user_access, fstat, openat},
};

/// `PSFA_CHDIR` from XNU `bsd/sys/spawn_internal.h`.
const PSFA_CHDIR: c_int = 5;
/// `PSFA_FCHDIR` from XNU `bsd/sys/spawn_internal.h`.
const PSFA_FCHDIR: c_int = 6;

/// `psfaa_openargs` arm of `struct _psfa_action` — only included so
/// [`RawAction`] matches XNU's exact element stride (`1040` bytes).
#[repr(C)]
struct RawOpenArgs {
    oflag: c_int,
    mode: libc::mode_t,
    path: [u8; PATH_MAX],
}

#[repr(C)]
union RawActionArgs {
    open: ManuallyDrop<RawOpenArgs>,
    dup2_newfiledes: c_int,
    chdir_path: [u8; PATH_MAX],
}

/// One action record (`_psfa_action_t`) from XNU `bsd/sys/spawn_internal.h`.
#[repr(C)]
struct RawAction {
    action_type: c_int,
    filedes: c_int,
    args: RawActionArgs,
}

/// Header of `struct _posix_spawn_file_actions` from XNU
/// `bsd/sys/spawn_internal.h`, immediately followed by `psfa_act_acts[]`.
#[repr(C)]
struct RawFileActionsHeader {
    alloc: c_int,
    count: c_int,
}

// Sanity-check our Rust struct definitions against the Darwin 64-bit
// (`arm64` / `x86_64`) syscall ABI; `verify_file_actions_layout` is the
// authoritative runtime check against the running OS.
const _: () = {
    assert!(PATH_MAX == 1024);
    assert!(size_of::<libc::mode_t>() == 2);
    assert!(size_of::<RawFileActionsHeader>() == 8);
    assert!(align_of::<RawAction>() == 4);
    assert!(size_of::<RawAction>() == 1040);
    assert!(offset_of!(RawAction, action_type) == 0);
    assert!(offset_of!(RawAction, filedes) == 4);
    assert!(offset_of!(RawAction, args) == 8);
};

/// Extracts the NUL-terminated path from a `PSFA_CHDIR` action, or `None` if
/// the fixed-size buffer has no NUL terminator.
fn action_chdir_path(action: &RawAction) -> Option<CStr<'_, Fat>> {
    debug_assert_eq!(action.action_type, PSFA_CHDIR);
    // SAFETY: `action.action_type == PSFA_CHDIR`, so `chdir_path` is active.
    let path_buf = unsafe { &action.args.chdir_path };
    let nul = path_buf.iter().position(|&byte| byte == 0)?;
    // SAFETY: `path_buf[..=nul]` ends with its first and only NUL byte.
    Some(unsafe { CStr::<Fat>::from_units_with_nul_unchecked(&path_buf[..=nul]) })
}

/// Returns the slice of initialized actions inside `file_actions`, `Ok(None)`
/// if it is empty (null inner pointer or zero actions), or `Err(Error::INVAL)`
/// if the header is malformed (misaligned or out-of-range count).
///
/// # Safety
///
/// `file_actions` must be a valid initialized (or null-pointer)
/// `posix_spawn_file_actions_t` whose internal layout matches XNU's
/// `struct _posix_spawn_file_actions`, and must not be mutated during the
/// returned borrow.
unsafe fn raw_actions(
    file_actions: &libc::posix_spawn_file_actions_t,
) -> Result<Option<&[RawAction]>> {
    let raw: *const c_void = *file_actions;
    if raw.is_null() {
        return Ok(None);
    }
    let header_ptr = raw.cast::<RawFileActionsHeader>();
    if !header_ptr.is_aligned() {
        return Err(Error::INVAL);
    }
    // SAFETY: caller guarantees `raw` points to libSystem's
    // `struct _posix_spawn_file_actions` and is immutable for this borrow.
    let header = unsafe { &*header_ptr };
    if header.count == 0 {
        return Ok(None);
    }
    if header.count < 0 || header.count > header.alloc {
        return Err(Error::INVAL);
    }
    let count = usize::try_from(header.count).map_err(|_| Error::INVAL)?;
    // SAFETY: `header.count <= header.alloc` action entries immediately follow
    // `RawFileActionsHeader`, and `size_of::<RawFileActionsHeader>()` is a
    // multiple of `align_of::<RawAction>()`.
    Ok(Some(unsafe { slice::from_raw_parts(header_ptr.add(1).cast::<RawAction>(), count) }))
}

/// Verifies at runtime that libSystem's opaque `posix_spawn_file_actions_t`
/// matches the XNU `struct _posix_spawn_file_actions` layout read by
/// [`open_directory`].
///
/// Probes three `_np` actions (growing past XNU's initial two-slot allocation)
/// plus the POSIX.1-2024 `addchdir` / `addfchdir` symbols when present (macOS
/// 26+), checking the header, element stride, action discriminants, path
/// offset, and descriptor offset against the running OS.
#[must_use]
pub fn verify_file_actions_layout() -> bool {
    const PATH_1: &core::ffi::CStr = c"/fspy_probe_chdir_1";
    const PATH_2: &core::ffi::CStr = c"/fspy_probe_chdir_2";
    const PATH_STD: &core::ffi::CStr = c"/fspy_probe_chdir_std";
    const PROBE_FD_NP: c_int = 123;
    const PROBE_FD_STD: c_int = 124;

    type AddChdirFn =
        unsafe extern "C" fn(*mut libc::posix_spawn_file_actions_t, *const libc::c_char) -> c_int;
    type AddFchdirFn = unsafe extern "C" fn(*mut libc::posix_spawn_file_actions_t, c_int) -> c_int;

    let mut file_actions = MaybeUninit::<libc::posix_spawn_file_actions_t>::uninit();
    // SAFETY: `file_actions` points to writable storage for initialization.
    if unsafe { libc::posix_spawn_file_actions_init(file_actions.as_mut_ptr()) } != 0 {
        return false;
    }
    let fa_ptr = file_actions.as_mut_ptr();
    let verified = (|| {
        // SAFETY: `fa_ptr` was initialized above and all probe C strings are
        // static NUL-terminated strings.
        unsafe {
            if libc::posix_spawn_file_actions_addchdir_np(fa_ptr, PATH_1.as_ptr()) != 0 {
                return false;
            }
            if libc::posix_spawn_file_actions_addfchdir_np(fa_ptr, PROBE_FD_NP) != 0 {
                return false;
            }
            if libc::posix_spawn_file_actions_addchdir_np(fa_ptr, PATH_2.as_ptr()) != 0 {
                return false;
            }

            let mut expected_count = 3usize;
            let path_chdir_sym =
                libc::dlsym(libc::RTLD_DEFAULT, c"posix_spawn_file_actions_addchdir".as_ptr());
            let probed_path_chdir = !path_chdir_sym.is_null();
            if probed_path_chdir {
                let add_path_chdir =
                    core::mem::transmute::<*mut c_void, AddChdirFn>(path_chdir_sym);
                if add_path_chdir(fa_ptr, PATH_STD.as_ptr()) != 0 {
                    return false;
                }
                expected_count += 1;
            }

            let fd_chdir_sym =
                libc::dlsym(libc::RTLD_DEFAULT, c"posix_spawn_file_actions_addfchdir".as_ptr());
            let probed_fd_chdir = !fd_chdir_sym.is_null();
            if probed_fd_chdir {
                let add_fd_chdir = core::mem::transmute::<*mut c_void, AddFchdirFn>(fd_chdir_sym);
                if add_fd_chdir(fa_ptr, PROBE_FD_STD) != 0 {
                    return false;
                }
                expected_count += 1;
            }

            let Ok(Some(acts)) = raw_actions(&*fa_ptr) else {
                return false;
            };
            if acts.len() != expected_count {
                return false;
            }
            let matches_path_chdir = |act: &RawAction, expected: &core::ffi::CStr| {
                act.action_type == PSFA_CHDIR
                    && action_chdir_path(act)
                        .is_some_and(|p| p.as_units_with_nul() == expected.to_bytes_with_nul())
            };
            let matches_fd_chdir = |act: &RawAction, expected: c_int| {
                act.action_type == PSFA_FCHDIR && act.filedes == expected
            };

            if !matches_path_chdir(&acts[0], PATH_1)
                || !matches_fd_chdir(&acts[1], PROBE_FD_NP)
                || !matches_path_chdir(&acts[2], PATH_2)
            {
                return false;
            }
            let mut next = 3;
            if probed_path_chdir {
                if !matches_path_chdir(&acts[next], PATH_STD) {
                    return false;
                }
                next += 1;
            }
            !probed_fd_chdir || matches_fd_chdir(&acts[next], PROBE_FD_STD)
        }
    })();
    // SAFETY: `fa_ptr` was initialized above and is destroyed once.
    let _ = unsafe { libc::posix_spawn_file_actions_destroy(fa_ptr) };
    verified
}

/// Checks that `fd` is a searchable directory, matching XNU's `fchdir` error
/// codes (`EBADF` for closed descriptors, `EINVAL` for non-vnode descriptors
/// such as pipes/sockets, `ENOTDIR` for non-directories, `EACCES` without
/// search permission).
fn validate_fchdir_fd(fd: BorrowedFd<'_>) -> Result<()> {
    // `fgetattrlist` calls `file_vnode` first, just like XNU's `fchdir`.
    let access = fgetattrlist_user_access(fd)?;
    if !fstat(fd)?.is_dir {
        return Err(Error::NOTDIR);
    }
    if !access.contains(AccessFlags::X_OK) {
        return Err(Error::ACCES);
    }
    Ok(())
}

/// The directory a spawned child starts in, borrowing any `PSFA_FCHDIR`
/// descriptor from the enclosing `posix_spawn` call for `'a`.
pub struct Directory<'a> {
    start: BorrowedFd<'a>,
    opened: Option<OwnedFd>,
}

impl Directory<'_> {
    /// Returns a descriptor for the directory the spawned child will start in.
    #[must_use]
    pub fn as_fd(&self) -> BorrowedFd<'_> {
        self.opened.as_ref().map_or(self.start, OwnedFd::as_fd)
    }
}

/// Opens the directory that `file_actions` change to, or returns `None` if
/// they contain no directory changes.
///
/// Replays every `PSFA_CHDIR` and `PSFA_FCHDIR` action in order and fails with
/// the same errno the spawn would when a directory change fails.
///
/// # Errors
///
/// Returns the OS error if any `PSFA_CHDIR` or `PSFA_FCHDIR` action fails (for
/// example `ENOENT`, `ENOTDIR`, `EACCES`, `EBADF`, or `EINVAL`), or
/// [`Error::INVAL`] if a non-empty `file_actions` blob is malformed.
///
/// # Safety
///
/// - If `Some`, `file_actions` must point to a valid initialized (or null
///   inner pointer) `posix_spawn_file_actions_t` that is not mutated for `'a`.
/// - [`verify_file_actions_layout`] must have returned `true` on this OS.
/// - Any descriptor referenced by `PSFA_FCHDIR` must remain open for `'a`
///   (guaranteed for the duration of the enclosing `posix_spawn` call).
pub unsafe fn open_directory<'a>(
    file_actions: Option<&'a libc::posix_spawn_file_actions_t>,
) -> Result<Option<Directory<'a>>> {
    let Some(file_actions) = file_actions else {
        return Ok(None);
    };
    // SAFETY: caller guarantees layout verification passed and `file_actions`
    // is immutable for `'a`.
    let Some(acts) = (unsafe { raw_actions(file_actions)? }) else {
        return Ok(None);
    };

    let mut directory: Option<Directory<'a>> = None;
    for action in acts {
        match action.action_type {
            PSFA_CHDIR => {
                let path = action_chdir_path(action).ok_or(Error::INVAL)?;
                let base = directory.as_ref().map_or(CWD, Directory::as_fd);
                let opened = openat(base, path, OFlags::SEARCH | OFlags::CLOEXEC, Mode::empty())?;
                directory = Some(Directory { start: CWD, opened: Some(opened) });
            }
            PSFA_FCHDIR => {
                if action.filedes < 0 {
                    return Err(Error::BADF);
                }
                // SAFETY: `action.filedes` is non-negative and stays open for
                // `'a`. XNU's `PSFA_FCHDIR` looks it up in the parent's
                // descriptor table (via `file_vnode`, which reads
                // `current_proc()`), even if an earlier action replaces that fd
                // in the child.
                let fd = unsafe { BorrowedFd::borrow_raw(action.filedes) };
                validate_fchdir_fd(fd)?;
                directory = Some(Directory { start: fd, opened: None });
            }
            _ => {}
        }
    }
    Ok(directory)
}

#[cfg(test)]
mod tests {
    use std::{
        ffi::CString,
        fs::{self, File, Permissions},
        mem::MaybeUninit,
        os::{
            fd::{AsRawFd as _, FromRawFd as _, OwnedFd as StdOwnedFd},
            unix::{ffi::OsStrExt as _, fs::PermissionsExt as _},
        },
        path::Path,
    };

    use fspy_nostd::fs::fcntl_getpath;

    use super::*;

    fn dir_path(dir: &Directory<'_>) -> std::path::PathBuf {
        let mut buf = [MaybeUninit::uninit(); PATH_MAX];
        let path = fcntl_getpath(dir.as_fd(), &mut buf).unwrap().count();
        std::path::PathBuf::from(std::ffi::OsStr::from_bytes(path.as_units()))
    }

    fn c_path(path: &Path) -> CString {
        CString::new(path.as_os_str().as_bytes()).unwrap()
    }

    #[test]
    fn layout_probe_succeeds() {
        assert!(verify_file_actions_layout());
    }

    #[test]
    fn null_and_empty_return_none() {
        // SAFETY: `None` is explicitly handled.
        assert!(unsafe { open_directory(None) }.unwrap().is_none());

        let mut fa = MaybeUninit::uninit();
        // SAFETY: initialized, inspected, and destroyed in order.
        unsafe {
            assert_eq!(libc::posix_spawn_file_actions_init(fa.as_mut_ptr()), 0);
            assert!(open_directory(fa.as_ptr().as_ref()).unwrap().is_none());
            assert_eq!(libc::posix_spawn_file_actions_addclose(fa.as_mut_ptr(), 99), 0);
            assert!(open_directory(fa.as_ptr().as_ref()).unwrap().is_none());
            assert_eq!(libc::posix_spawn_file_actions_destroy(fa.as_mut_ptr()), 0);
        }
    }

    #[test]
    fn malformed_blob_returns_einval() {
        #[repr(C)]
        struct FakeFileActions {
            header: RawFileActionsHeader,
            action: RawAction,
        }

        // `count > alloc`
        let mut bad_count = FakeFileActions {
            header: RawFileActionsHeader { alloc: 1, count: 2 },
            action: RawAction {
                action_type: PSFA_CHDIR,
                filedes: 0,
                args: RawActionArgs { chdir_path: [0; PATH_MAX] },
            },
        };
        let fa: libc::posix_spawn_file_actions_t = (&raw mut bad_count).cast();
        // SAFETY: `fa` points to a valid `FakeFileActions` for the duration of this call.
        assert_eq!(unsafe { open_directory(Some(&fa)) }.err(), Some(Error::INVAL));

        // `PSFA_CHDIR` missing NUL terminator
        let mut no_nul = FakeFileActions {
            header: RawFileActionsHeader { alloc: 1, count: 1 },
            action: RawAction {
                action_type: PSFA_CHDIR,
                filedes: 0,
                args: RawActionArgs { chdir_path: [b'a'; PATH_MAX] },
            },
        };
        let fa: libc::posix_spawn_file_actions_t = (&raw mut no_nul).cast();
        // SAFETY: `fa` points to a valid `FakeFileActions` for the duration of this call.
        assert_eq!(unsafe { open_directory(Some(&fa)) }.err(), Some(Error::INVAL));
    }

    #[test]
    fn replays_chained_chdir_fchdir_and_moved_object() {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path().canonicalize().unwrap();
        let first = root.join("first");
        let second = root.join("second");
        let nested = first.join("nested");
        fs::create_dir_all(&nested).unwrap();
        fs::create_dir(&second).unwrap();
        let first_file = File::open(&first).unwrap();

        let mut fa = MaybeUninit::uninit();
        // SAFETY: `fa` is initialized and `first_file` stays open throughout.
        unsafe {
            assert_eq!(libc::posix_spawn_file_actions_init(fa.as_mut_ptr()), 0);
            assert_eq!(
                libc::posix_spawn_file_actions_addchdir_np(
                    fa.as_mut_ptr(),
                    c_path(&first).as_ptr()
                ),
                0
            );
            assert_eq!(
                libc::posix_spawn_file_actions_addchdir_np(fa.as_mut_ptr(), c"../second".as_ptr()),
                0
            );
            let dir = open_directory(fa.as_ptr().as_ref()).unwrap().unwrap();
            assert_eq!(dir_path(&dir), second);

            // Move the opaque handle to a new stack address — still works.
            let mut moved = fa.assume_init();
            assert_eq!(
                libc::posix_spawn_file_actions_addfchdir_np(&raw mut moved, first_file.as_raw_fd()),
                0
            );
            assert_eq!(
                libc::posix_spawn_file_actions_addchdir_np(&raw mut moved, c"nested".as_ptr()),
                0
            );
            let dir = open_directory(Some(&moved)).unwrap().unwrap();
            assert_eq!(dir_path(&dir), nested);

            assert_eq!(libc::posix_spawn_file_actions_destroy(&raw mut moved), 0);
        }
    }

    #[test]
    fn earlier_failing_chdir_is_not_masked_by_later_fchdir() {
        let tmp = tempfile::tempdir().unwrap();
        let valid_dir = File::open(tmp.path()).unwrap();
        let missing = tmp.path().join("does-not-exist");

        let mut fa = MaybeUninit::uninit();
        // SAFETY: `fa` is initialized and `valid_dir` stays open throughout.
        unsafe {
            assert_eq!(libc::posix_spawn_file_actions_init(fa.as_mut_ptr()), 0);
            assert_eq!(
                libc::posix_spawn_file_actions_addchdir_np(
                    fa.as_mut_ptr(),
                    c_path(&missing).as_ptr()
                ),
                0
            );
            assert_eq!(
                libc::posix_spawn_file_actions_addfchdir_np(fa.as_mut_ptr(), valid_dir.as_raw_fd()),
                0
            );
            assert_eq!(open_directory(fa.as_ptr().as_ref()).err(), Some(Error::NOENT));
            assert_eq!(libc::posix_spawn_file_actions_destroy(fa.as_mut_ptr()), 0);
        }
    }

    #[test]
    fn validates_fchdir_descriptors() {
        let tmp = tempfile::tempdir().unwrap();
        let file_path = tmp.path().join("regular");
        fs::write(&file_path, b"").unwrap();
        let reg = File::open(&file_path).unwrap();

        let no_search = tmp.path().join("no_search");
        fs::create_dir(&no_search).unwrap();
        let no_search_fd = File::open(&no_search).unwrap();
        fs::set_permissions(&no_search, Permissions::from_mode(0o644)).unwrap();

        let search_only = tmp.path().join("search_only");
        fs::create_dir(&search_only).unwrap();
        fs::set_permissions(&search_only, Permissions::from_mode(0o111)).unwrap();
        let search_only_c = c_path(&search_only);
        // SAFETY: valid C string and flags.
        let search_only_raw = unsafe { libc::open(search_only_c.as_ptr(), libc::O_SEARCH) };
        assert!(search_only_raw >= 0);
        // SAFETY: fresh descriptor from `open`.
        let search_only_fd = unsafe { StdOwnedFd::from_raw_fd(search_only_raw) };

        let mut pipe_fds = [0; 2];
        // SAFETY: writable two-element array.
        assert_eq!(unsafe { libc::pipe(pipe_fds.as_mut_ptr()) }, 0);
        // SAFETY: fresh descriptors from `pipe`.
        let (pipe_read, pipe_write) =
            unsafe { (StdOwnedFd::from_raw_fd(pipe_fds[0]), StdOwnedFd::from_raw_fd(pipe_fds[1])) };

        // Reserve and close a descriptor without opening anything else before checking it.
        // SAFETY: `reg` is open.
        let closed_raw = unsafe { libc::dup(reg.as_raw_fd()) };
        assert!(closed_raw >= 0);
        // SAFETY: `closed_raw` is a fresh dup'd descriptor.
        assert_eq!(unsafe { libc::close(closed_raw) }, 0);

        let check = |fd: c_int| -> Result<bool> {
            let mut fa = MaybeUninit::uninit();
            // SAFETY: initialized, inspected, and destroyed in order.
            unsafe {
                assert_eq!(libc::posix_spawn_file_actions_init(fa.as_mut_ptr()), 0);
                assert_eq!(libc::posix_spawn_file_actions_addfchdir_np(fa.as_mut_ptr(), fd), 0);
                let result = open_directory(fa.as_ptr().as_ref()).map(|dir| dir.is_some());
                assert_eq!(libc::posix_spawn_file_actions_destroy(fa.as_mut_ptr()), 0);
                result
            }
        };

        let regular_res = check(reg.as_raw_fd());
        let pipe_res = check(pipe_read.as_raw_fd());
        let closed_res = check(closed_raw);
        let no_search_res = check(no_search_fd.as_raw_fd());
        let search_only_res = check(search_only_fd.as_raw_fd());

        // Restore permissions before `tmp` drops.
        fs::set_permissions(&no_search, Permissions::from_mode(0o755)).unwrap();
        fs::set_permissions(&search_only, Permissions::from_mode(0o755)).unwrap();
        drop((pipe_read, pipe_write, search_only_fd, no_search_fd, reg));

        assert_eq!(regular_res.err(), Some(Error::NOTDIR));
        assert_eq!(pipe_res.err(), Some(Error::INVAL));
        assert_eq!(closed_res.err(), Some(Error::BADF));
        // Root bypasses directory search permission checks.
        // SAFETY: `geteuid` has no preconditions.
        if unsafe { libc::geteuid() } != 0 {
            assert_eq!(no_search_res.err(), Some(Error::ACCES));
        }
        assert_eq!(search_only_res.ok(), Some(true));
    }

    #[test]
    fn reads_posix_2024_addchdir_and_addfchdir_when_available() {
        type AddChdirFn = unsafe extern "C" fn(
            *mut libc::posix_spawn_file_actions_t,
            *const libc::c_char,
        ) -> c_int;
        type AddFchdirFn =
            unsafe extern "C" fn(*mut libc::posix_spawn_file_actions_t, c_int) -> c_int;

        // SAFETY: static NUL-terminated symbol names.
        let (path_chdir_sym, fd_chdir_sym) = unsafe {
            (
                libc::dlsym(libc::RTLD_DEFAULT, c"posix_spawn_file_actions_addchdir".as_ptr()),
                libc::dlsym(libc::RTLD_DEFAULT, c"posix_spawn_file_actions_addfchdir".as_ptr()),
            )
        };
        if path_chdir_sym.is_null() || fd_chdir_sym.is_null() {
            return;
        }
        // SAFETY: symbols match POSIX.1-2024 `posix_spawn_file_actions_add(f)chdir`.
        let (add_path_chdir, add_fd_chdir) = unsafe {
            (
                core::mem::transmute::<*mut c_void, AddChdirFn>(path_chdir_sym),
                core::mem::transmute::<*mut c_void, AddFchdirFn>(fd_chdir_sym),
            )
        };

        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path().canonicalize().unwrap();
        let first = root.join("first");
        let second = root.join("second");
        fs::create_dir(&first).unwrap();
        fs::create_dir(&second).unwrap();
        let second_file = File::open(&second).unwrap();

        let mut fa = MaybeUninit::uninit();
        // SAFETY: `fa` is initialized and `second_file` stays open throughout.
        unsafe {
            assert_eq!(libc::posix_spawn_file_actions_init(fa.as_mut_ptr()), 0);
            assert_eq!(add_path_chdir(fa.as_mut_ptr(), c_path(&first).as_ptr()), 0);
            let dir = open_directory(fa.as_ptr().as_ref()).unwrap().unwrap();
            assert_eq!(dir_path(&dir), first);

            assert_eq!(add_fd_chdir(fa.as_mut_ptr(), second_file.as_raw_fd()), 0);
            let dir = open_directory(fa.as_ptr().as_ref()).unwrap().unwrap();
            assert_eq!(dir_path(&dir), second);

            assert_eq!(libc::posix_spawn_file_actions_destroy(fa.as_mut_ptr()), 0);
        }
    }
}
