//! Replays the directory changes recorded in a macOS `posix_spawn_file_actions_t`.
//!
//! Limitation: `posix_spawnattr_t` (for example `POSIX_SPAWN_RESETIDS`) is not
//! inspected, so program lookup always uses the caller's effective credentials,
//! matching how `fspy_exec` resolves execs elsewhere on macOS.

use fspy_os::{
    BorrowedFd, CWD, Error, OwnedFd, Result,
    fs::{AccessFlags, Mode, OFlags, fgetattrlist_user_access, fstat, openat},
};
use fspy_protocol::macos::{ChdirAction, chdir_actions};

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
pub(super) struct Directory<'a> {
    start: BorrowedFd<'a>,
    opened: Option<OwnedFd>,
}

impl Directory<'_> {
    /// Returns a descriptor for the directory the spawned child will start in.
    #[must_use]
    pub(super) fn as_fd(&self) -> BorrowedFd<'_> {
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
/// - The supervisor must have verified this OS's `posix_spawn_file_actions_t`
///   layout at startup.
/// - Any descriptor referenced by `PSFA_FCHDIR` must remain open for `'a`
///   (guaranteed for the duration of the enclosing `posix_spawn` call).
pub(super) unsafe fn open_directory<'a>(
    file_actions: Option<&'a libc::posix_spawn_file_actions_t>,
) -> Result<Option<Directory<'a>>> {
    let Some(file_actions) = file_actions else {
        return Ok(None);
    };
    let mut directory: Option<Directory<'a>> = None;
    // SAFETY: caller guarantees layout verification passed and `file_actions`
    // is immutable for `'a`.
    for action in unsafe { chdir_actions(file_actions)? } {
        match action? {
            ChdirAction::Chdir(path) => {
                let base = directory.as_ref().map_or(CWD, Directory::as_fd);
                let opened = openat(base, path, OFlags::SEARCH | OFlags::CLOEXEC, Mode::empty())?;
                directory = Some(Directory { start: CWD, opened: Some(opened) });
            }
            ChdirAction::Fchdir(raw_fd) => {
                if raw_fd < 0 {
                    return Err(Error::BADF);
                }
                // SAFETY: `raw_fd` is non-negative and stays open for `'a`.
                // XNU's `PSFA_FCHDIR` looks it up in the parent's descriptor
                // table (via `file_vnode`, which reads `current_proc()`), even
                // if an earlier action replaces that fd in the child.
                let fd = unsafe { BorrowedFd::borrow_raw(raw_fd) };
                validate_fchdir_fd(fd)?;
                directory = Some(Directory { start: fd, opened: None });
            }
        }
    }
    Ok(directory)
}

#[cfg(test)]
mod tests {
    use core::ffi::{c_int, c_void};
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

    use fspy_os::fs::{PATH_MAX, fcntl_getpath};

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
    fn replays_chained_chdir_fchdir_and_moved_object() {
        let tmp = fspy_test_dir::tempdir().unwrap();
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
        let tmp = fspy_test_dir::tempdir().unwrap();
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
        let tmp = fspy_test_dir::tempdir().unwrap();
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

        // Pick a descriptor near the top of the table so parallel unit tests'
        // `open()` calls (which allocate the lowest unused fd) won't reuse it
        // between `close` and `check`.
        let mut rlim = MaybeUninit::<libc::rlimit>::uninit();
        // SAFETY: `rlim` is writable for `getrlimit`.
        assert_eq!(unsafe { libc::getrlimit(libc::RLIMIT_NOFILE, rlim.as_mut_ptr()) }, 0);
        // SAFETY: `getrlimit` succeeded and initialized `rlim`.
        let rlim_cur = unsafe { rlim.assume_init() }.rlim_cur;
        let min_fd = c_int::try_from(rlim_cur.min(1024)).unwrap().saturating_sub(16).max(0);
        // SAFETY: `reg` is open.
        let closed_raw = unsafe { libc::fcntl(reg.as_raw_fd(), libc::F_DUPFD_CLOEXEC, min_fd) };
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

        let tmp = fspy_test_dir::tempdir().unwrap();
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
