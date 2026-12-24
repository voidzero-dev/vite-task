//! `posix_spawn` can change the child's directory first, and then finds a
//! relative program in that directory. Under fspy, the same program must run.
//!
//! Only macOS's `posix_spawn` is intercepted. On Linux, fspy traces the `execve`
//! that the child calls after it changed its directory.
#![cfg(target_os = "macos")]

mod test_utils;

use std::{
    ffi::{CStr, CString},
    fs::{self, File, Permissions},
    mem::MaybeUninit,
    os::{
        fd::{AsRawFd as _, FromRawFd as _, OwnedFd},
        unix::{ffi::OsStrExt as _, fs::PermissionsExt as _},
    },
    path::Path,
    ptr::null,
};

use fspy::PathAccess;
use libc::{c_char, c_int, posix_spawn_file_actions_t};
use test_log::test;
use test_utils::{assert_contains, assert_not_contains};

/// Spawns `program` with `file_actions` and returns the raw `posix_spawn` error
/// code or the child's exit code on success.
fn try_spawn(
    program: &CStr,
    file_actions: *const posix_spawn_file_actions_t,
) -> Result<c_int, c_int> {
    let argv = [program.as_ptr(), null()];
    let envp = [null::<c_char>()];
    let mut pid = 0;
    // SAFETY: the arrays are NULL-terminated, and `file_actions` is initialized.
    let error = unsafe {
        libc::posix_spawn(
            &raw mut pid,
            program.as_ptr(),
            file_actions,
            null(),
            argv.as_ptr().cast(),
            envp.as_ptr().cast(),
        )
    };
    if error != 0 {
        return Err(error);
    }
    let mut status = 0;
    loop {
        // SAFETY: `pid` is a child of this process, and `status` is writable.
        let waited = unsafe { libc::waitpid(pid, &raw mut status, 0) };
        if waited == pid {
            break;
        }
        assert_eq!(waited, -1);
        assert_eq!(std::io::Error::last_os_error().raw_os_error(), Some(libc::EINTR));
    }
    assert!(libc::WIFEXITED(status), "wait status {status:#x}");
    Ok(libc::WEXITSTATUS(status))
}

fn spawn(program: &CStr, file_actions: *const posix_spawn_file_actions_t) -> c_int {
    try_spawn(program, file_actions).unwrap_or_else(|err| panic!("spawn {program:?} failed: {err}"))
}

/// Initializes a `posix_spawn_file_actions_t` with `addchdir_np` and returns
/// it by value so the caller holds it at a different stack address.
fn make_chdir_actions(dir: &CStr) -> posix_spawn_file_actions_t {
    let mut fa = MaybeUninit::uninit();
    // SAFETY: `fa` is initialized and `dir` is a valid C string.
    unsafe {
        assert_eq!(libc::posix_spawn_file_actions_init(fa.as_mut_ptr()), 0);
        assert_eq!(libc::posix_spawn_file_actions_addchdir_np(fa.as_mut_ptr(), dir.as_ptr()), 0);
        fa.assume_init()
    }
}

/// Spawns `./program` in the directories under `dir` that exit with 1, 2 and 3.
fn spawn_in_each_directory(dir: &Path) {
    type AddChdirFn = unsafe extern "C" fn(*mut posix_spawn_file_actions_t, *const c_char) -> c_int;
    type AddFchdirFn = unsafe extern "C" fn(*mut posix_spawn_file_actions_t, c_int) -> c_int;

    let first = CString::new(dir.join("first").as_os_str().as_bytes()).unwrap();
    let first_file = File::open(dir.join("first")).unwrap();
    let second_file = File::open(dir.join("second")).unwrap();
    let mut file_actions = MaybeUninit::uninit();
    let file_actions = file_actions.as_mut_ptr();
    // SAFETY: `file_actions` is initialized before it's used and destroyed
    // before it's initialized again, and the directories stay open.
    unsafe {
        assert_eq!(libc::posix_spawn_file_actions_init(file_actions), 0);
        assert_eq!(libc::posix_spawn_file_actions_addchdir_np(file_actions, first.as_ptr()), 0);
        assert_eq!(spawn(c"./program", file_actions), 1);
        // A relative directory starts at the previous one.
        assert_eq!(
            libc::posix_spawn_file_actions_addchdir_np(file_actions, c"../second".as_ptr()),
            0
        );
        assert_eq!(spawn(c"./program", file_actions), 2);
        assert_eq!(
            libc::posix_spawn_file_actions_addfchdir_np(file_actions, first_file.as_raw_fd()),
            0
        );
        assert_eq!(spawn(c"./program", file_actions), 1);
        assert_eq!(libc::posix_spawn_file_actions_addchdir_np(file_actions, c"nested".as_ptr()), 0);
        assert_eq!(spawn(c"./program", file_actions), 3);
        libc::posix_spawn_file_actions_destroy(file_actions);

        // Moving `posix_spawn_file_actions_t` by value changes `&file_actions`,
        // which must still resolve the recorded directory.
        let mut moved = make_chdir_actions(&first);
        assert_eq!(spawn(c"./program", &raw const moved), 1);
        libc::posix_spawn_file_actions_destroy(&raw mut moved);

        // The descriptor is the parent's, whatever the child has there by then.
        assert_eq!(libc::posix_spawn_file_actions_init(file_actions), 0);
        assert_eq!(
            libc::posix_spawn_file_actions_adddup2(
                file_actions,
                second_file.as_raw_fd(),
                first_file.as_raw_fd()
            ),
            0
        );
        assert_eq!(
            libc::posix_spawn_file_actions_addfchdir_np(file_actions, first_file.as_raw_fd()),
            0
        );
        assert_eq!(spawn(c"./program", file_actions), 1);
        libc::posix_spawn_file_actions_destroy(file_actions);

        // POSIX.1-2024 `addchdir` / `addfchdir` (macOS 26+, used by Node.js / libuv).
        let path_chdir_sym =
            libc::dlsym(libc::RTLD_DEFAULT, c"posix_spawn_file_actions_addchdir".as_ptr());
        let fd_chdir_sym =
            libc::dlsym(libc::RTLD_DEFAULT, c"posix_spawn_file_actions_addfchdir".as_ptr());
        if !path_chdir_sym.is_null() && !fd_chdir_sym.is_null() {
            let add_path_chdir =
                core::mem::transmute::<*mut libc::c_void, AddChdirFn>(path_chdir_sym);
            let add_fd_chdir = core::mem::transmute::<*mut libc::c_void, AddFchdirFn>(fd_chdir_sym);
            assert_eq!(libc::posix_spawn_file_actions_init(file_actions), 0);
            assert_eq!(add_path_chdir(file_actions, first.as_ptr()), 0);
            assert_eq!(spawn(c"./program", file_actions), 1);
            assert_eq!(add_fd_chdir(file_actions, second_file.as_raw_fd()), 0);
            assert_eq!(spawn(c"./program", file_actions), 2);
            libc::posix_spawn_file_actions_destroy(file_actions);
        }

        // The same object, now without a directory.
        assert_eq!(libc::posix_spawn_file_actions_init(file_actions), 0);
        let program = CString::new(dir.join("second/program").as_os_str().as_bytes()).unwrap();
        assert_eq!(spawn(&program, file_actions), 2);
        std::env::set_current_dir(dir.join("first/nested")).unwrap();
        assert_eq!(spawn(c"./program", file_actions), 3);
        libc::posix_spawn_file_actions_destroy(file_actions);
    }
}

#[test(tokio::test)]
async fn relative_program_runs_in_the_new_directory() -> anyhow::Result<()> {
    let tmp_dir = tempfile::tempdir()?;
    let dir = tmp_dir.path().canonicalize()?;
    let programs = [("first", 1), ("second", 2), ("first/nested", 3)]
        .map(|(name, exit_code)| (dir.join(name).join("program"), exit_code));
    for (program, exit_code) in &programs {
        fs::create_dir(program.parent().unwrap())?;
        fs::write(program, format!("#!/bin/sh\nexit {exit_code}\n"))?;
        fs::set_permissions(program, Permissions::from_mode(0o755))?;
    }

    let accesses = track_fn!(dir.to_str().unwrap().to_owned(), |dir: String| {
        spawn_in_each_directory(Path::new(&dir));
    })
    .await?;
    for (program, _) in &programs {
        assert_contains(&accesses, program, PathAccess::Read);
    }
    Ok(())
}

/// Failing directory actions (an earlier missing `addchdir`, or an invalid
/// `addfchdir` descriptor) fail before resolving the program and report no
/// spurious program read.
#[test(tokio::test)]
async fn failing_chdir_and_fchdir_actions_fail_before_program_lookup() -> anyhow::Result<()> {
    let tmp_dir = tempfile::tempdir()?;
    let dir = tmp_dir.path().canonicalize()?;
    let program = dir.join("program");
    fs::write(&program, "#!/bin/sh\nexit 0\n")?;
    fs::set_permissions(&program, Permissions::from_mode(0o755))?;
    let regular = dir.join("regular");
    fs::write(&regular, b"")?;

    let accesses = track_fn!(dir.to_str().unwrap().to_owned(), |dir: String| {
        let dir = Path::new(&dir);
        let program_c = CString::new(dir.join("program").as_os_str().as_bytes()).unwrap();
        let missing_c = CString::new(dir.join("missing").as_os_str().as_bytes()).unwrap();
        let dir_file = File::open(dir).unwrap();
        let reg_file = File::open(dir.join("regular")).unwrap();
        let mut pipe_fds = [0; 2];
        // SAFETY: writable two-element array.
        assert_eq!(unsafe { libc::pipe(pipe_fds.as_mut_ptr()) }, 0);
        // SAFETY: fresh descriptors from `pipe`.
        let (pipe_read, pipe_write) =
            unsafe { (OwnedFd::from_raw_fd(pipe_fds[0]), OwnedFd::from_raw_fd(pipe_fds[1])) };
        // SAFETY: `reg_file` is open.
        let closed_fd = unsafe { libc::dup(reg_file.as_raw_fd()) };
        assert!(closed_fd >= 0);
        // SAFETY: `closed_fd` is a fresh dup'd descriptor.
        assert_eq!(unsafe { libc::close(closed_fd) }, 0);

        let mut fa = MaybeUninit::uninit();
        let fa = fa.as_mut_ptr();
        // SAFETY: `fa` is initialized and destroyed around each case.
        unsafe {
            // An earlier missing `addchdir` must not be masked by a later valid `addfchdir`.
            assert_eq!(libc::posix_spawn_file_actions_init(fa), 0);
            assert_eq!(libc::posix_spawn_file_actions_addchdir_np(fa, missing_c.as_ptr()), 0);
            assert_eq!(libc::posix_spawn_file_actions_addfchdir_np(fa, dir_file.as_raw_fd()), 0);
            assert_eq!(try_spawn(&program_c, fa), Err(libc::ENOENT));
            libc::posix_spawn_file_actions_destroy(fa);

            // Invalid `addfchdir` descriptors fail with XNU's exact errnos.
            for (fd, expected) in [
                (reg_file.as_raw_fd(), libc::ENOTDIR),
                (pipe_read.as_raw_fd(), libc::EINVAL),
                (closed_fd, libc::EBADF),
            ] {
                assert_eq!(libc::posix_spawn_file_actions_init(fa), 0);
                assert_eq!(libc::posix_spawn_file_actions_addfchdir_np(fa, fd), 0);
                assert_eq!(try_spawn(&program_c, fa), Err(expected));
                libc::posix_spawn_file_actions_destroy(fa);
            }
        }
        drop((pipe_read, pipe_write));
    })
    .await?;

    assert_not_contains(&accesses, &program);
    Ok(())
}

/// If a directory opened for `addfchdir_np` is renamed before `posix_spawn` and
/// a decoy is created at the old path, the child must still run the program
/// inside the open directory.
#[test(tokio::test)]
async fn renamed_fchdir_directory_runs_open_directory_program() -> anyhow::Result<()> {
    let tmp_dir = tempfile::tempdir()?;
    let dir = tmp_dir.path().canonicalize()?;
    let old_dir = dir.join("old");
    let new_dir = dir.join("new");
    fs::create_dir(&old_dir)?;
    fs::write(old_dir.join("program"), "#!/bin/sh\nexit 17\n")?;
    fs::set_permissions(old_dir.join("program"), Permissions::from_mode(0o755))?;

    track_fn!(
        (old_dir.to_str().unwrap().to_owned(), new_dir.to_str().unwrap().to_owned()),
        |(old_dir, new_dir): (String, String)| {
            let open_dir = File::open(&old_dir).unwrap();
            fs::rename(&old_dir, &new_dir).unwrap();
            fs::create_dir(&old_dir).unwrap();
            fs::write(Path::new(&old_dir).join("program"), "#!/bin/sh\nexit 99\n").unwrap();
            fs::set_permissions(Path::new(&old_dir).join("program"), Permissions::from_mode(0o755))
                .unwrap();

            let mut fa = MaybeUninit::uninit();
            // SAFETY: `fa` is initialized and `open_dir` stays open throughout.
            unsafe {
                assert_eq!(libc::posix_spawn_file_actions_init(fa.as_mut_ptr()), 0);
                assert_eq!(
                    libc::posix_spawn_file_actions_addfchdir_np(
                        fa.as_mut_ptr(),
                        open_dir.as_raw_fd()
                    ),
                    0
                );
                assert_eq!(spawn(c"./program", fa.as_ptr()), 17);
                libc::posix_spawn_file_actions_destroy(fa.as_mut_ptr());
            }
        }
    )
    .await?;
    Ok(())
}

/// `posix_spawnp` with a relative `PATH` entry resolves candidates in the
/// directory `file_actions` changes to, not the caller's directory.
#[test(tokio::test)]
async fn posix_spawnp_searches_relative_path_in_new_directory() -> anyhow::Result<()> {
    let tmp_dir = tempfile::tempdir()?;
    let dir = tmp_dir.path().canonicalize()?;
    let first_tool = dir.join("first/bin/tool");
    let second_tool = dir.join("second/bin/tool");
    for (tool, exit_code) in [(&first_tool, 4), (&second_tool, 5)] {
        fs::create_dir_all(tool.parent().unwrap())?;
        fs::write(tool, format!("#!/bin/sh\nexit {exit_code}\n"))?;
        fs::set_permissions(tool, Permissions::from_mode(0o755))?;
    }

    let accesses = track_fn!(dir.to_str().unwrap().to_owned(), |dir: String| {
        let dir = Path::new(&dir);
        let first = CString::new(dir.join("first").as_os_str().as_bytes()).unwrap();
        let second = CString::new(dir.join("second").as_os_str().as_bytes()).unwrap();
        // SAFETY: single-threaded subprocess setting `PATH` to a relative entry.
        unsafe { std::env::set_var("PATH", "bin") };

        let spawnp = |target_dir: &CStr| -> c_int {
            let mut fa = MaybeUninit::uninit();
            let argv = [c"tool".as_ptr(), null()];
            let envp = [null::<c_char>()];
            let mut pid = 0;
            // SAFETY: `fa` is initialized, `target_dir` and `argv`/`envp` are valid.
            unsafe {
                assert_eq!(libc::posix_spawn_file_actions_init(fa.as_mut_ptr()), 0);
                assert_eq!(
                    libc::posix_spawn_file_actions_addchdir_np(
                        fa.as_mut_ptr(),
                        target_dir.as_ptr()
                    ),
                    0
                );
                assert_eq!(
                    libc::posix_spawnp(
                        &raw mut pid,
                        c"tool".as_ptr(),
                        fa.as_ptr(),
                        null(),
                        argv.as_ptr().cast(),
                        envp.as_ptr().cast(),
                    ),
                    0
                );
                libc::posix_spawn_file_actions_destroy(fa.as_mut_ptr());
            }
            let mut status = 0;
            loop {
                // SAFETY: `pid` is a child of this process, and `status` is writable.
                let waited = unsafe { libc::waitpid(pid, &raw mut status, 0) };
                if waited == pid {
                    break;
                }
                assert_eq!(waited, -1);
                assert_eq!(std::io::Error::last_os_error().raw_os_error(), Some(libc::EINTR));
            }
            assert!(libc::WIFEXITED(status), "wait status {status:#x}");
            libc::WEXITSTATUS(status)
        };

        assert_eq!(spawnp(&first), 4);
        assert_eq!(spawnp(&second), 5);
    })
    .await?;

    assert_contains(&accesses, &first_tool, PathAccess::Read);
    assert_contains(&accesses, &second_tool, PathAccess::Read);
    Ok(())
}
