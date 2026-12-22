//! A tracked program runs in the launcher's process, whose `exe` link in
//! `/proc` names the launcher. The program must still find itself there, by
//! any name of the link and through any call, as it does untracked: .NET,
//! Bun and self-extracting programs read their own executable this way.
#![cfg(target_os = "linux")]

mod test_utils;

use std::{
    ffi::{CStr, CString, OsString},
    iter::once,
    os::unix::ffi::OsStrExt as _,
    ptr::null,
};

use fspy::PathAccess;
use libc::{c_char, c_int, c_long};
use test_log::test;
use test_utils::{assert_contains, command_for_fn};

fn errno() -> c_int {
    std::io::Error::last_os_error().raw_os_error().unwrap()
}

/// Describes a file by device and inode, and the link itself as `symlink`,
/// whose inode differs between processes.
fn describe(mode: u32, file: String) -> String {
    if mode & libc::S_IFMT == libc::S_IFLNK { "symlink".to_owned() } else { file }
}

fn stat_at(dirfd: c_int, path: &CStr, flags: c_int) -> Result<String, c_int> {
    let mut stat = std::mem::MaybeUninit::<libc::stat>::uninit();
    // SAFETY: `path` is a valid C string and `stat` is writable storage.
    if unsafe { libc::fstatat(dirfd, path.as_ptr(), stat.as_mut_ptr(), flags) } != 0 {
        return Err(errno());
    }
    // SAFETY: `fstatat` succeeded.
    let stat = unsafe { stat.assume_init() };
    Ok(describe(stat.st_mode, format!("{}:{}", stat.st_dev, stat.st_ino)))
}

/// Calls the `statx` system call directly: glibc added its wrapper in 2.28.
fn statx(dirfd: c_int, path: &CStr, flags: c_int) -> Result<String, c_int> {
    const STATX_TYPE: u32 = 0x1;
    const STATX_INO: u32 = 0x100;
    // The kernel's `struct statx`, with `stx_mode` at byte 28 and `stx_ino`
    // at byte 32.
    let mut buf = vec![0u8; 256];
    // SAFETY: `path` is a valid C string and `buf` is writable storage of the
    // size that the kernel writes.
    let ret = unsafe {
        libc::syscall(
            libc::SYS_statx,
            dirfd,
            path.as_ptr(),
            flags,
            STATX_TYPE | STATX_INO,
            buf.as_mut_ptr(),
        )
    };
    if ret != 0 {
        return Err(errno());
    }
    let mode = u16::from_ne_bytes(buf[28..30].try_into().unwrap());
    let ino = u64::from_ne_bytes(buf[32..40].try_into().unwrap());
    Ok(describe(mode.into(), ino.to_string()))
}

/// Describes and closes the descriptor that an open call returned.
fn opened(fd: c_long) -> Result<String, c_int> {
    let fd = c_int::try_from(fd).unwrap();
    if fd < 0 {
        return Err(errno());
    }
    let opened = stat_at(fd, c"", libc::AT_EMPTY_PATH);
    // SAFETY: the caller opened `fd`, and it is closed once.
    unsafe { libc::close(fd) };
    opened
}

fn openat(dirfd: c_int, path: &CStr, flags: c_int) -> Result<String, c_int> {
    // SAFETY: `path` is a valid C string.
    opened(unsafe { libc::openat(dirfd, path.as_ptr(), flags | libc::O_CLOEXEC) }.into())
}

fn openat2(dirfd: c_int, path: &CStr, resolve: u64) -> Result<String, c_int> {
    // SAFETY: `open_how` is plain data, and all zeroes is a valid value.
    let mut how: libc::open_how = unsafe { std::mem::zeroed() };
    how.flags = (libc::O_RDONLY | libc::O_CLOEXEC).try_into().unwrap();
    how.resolve = resolve;
    // SAFETY: `path` is a valid C string and `how` is an `open_how` of the
    // size passed.
    opened(unsafe {
        libc::syscall(
            libc::SYS_openat2,
            dirfd,
            path.as_ptr(),
            &raw const how,
            size_of::<libc::open_how>(),
        )
    })
}

/// What a program sees through `path` at `dirfd`, by each call that reads
/// it, following the link or not.
fn view(dirfd: c_int, path: &CStr) -> Vec<Result<String, c_int>> {
    let mut target = vec![0u8; 4096];
    // SAFETY: `path` is a valid C string and `target` is writable storage of
    // the size passed.
    let len = unsafe { libc::readlinkat(dirfd, path.as_ptr(), target.as_mut_ptr().cast(), 4096) };
    let readlink = usize::try_from(len).map_err(|_| errno()).map(|len| {
        target.truncate(len);
        String::from_utf8(target).unwrap()
    });
    vec![
        readlink,
        stat_at(dirfd, path, 0),
        stat_at(dirfd, path, libc::AT_SYMLINK_NOFOLLOW),
        statx(dirfd, path, 0),
        statx(dirfd, path, libc::AT_SYMLINK_NOFOLLOW),
        openat(dirfd, path, libc::O_RDONLY),
        openat(dirfd, path, libc::O_RDONLY | libc::O_NOFOLLOW),
        openat(dirfd, path, libc::O_PATH | libc::O_NOFOLLOW),
        // `O_PATH` drops the access mode, so this follows the link.
        openat(dirfd, path, libc::O_PATH | libc::O_WRONLY | libc::O_TRUNC),
        openat2(dirfd, path, 0),
        openat2(dirfd, path, libc::RESOLVE_NO_MAGICLINKS),
    ]
}

/// What the program sees of its `exe` link by each of its names.
fn exe_views() -> Vec<String> {
    // SAFETY: `gettid` takes no arguments. The libc wrapper needs glibc 2.30.
    let tid = unsafe { libc::syscall(libc::SYS_gettid) };
    let mut views = Vec::new();
    for (name, path) in [
        ("/proc/self/exe", "/proc/self/exe".to_owned()),
        ("//proc/self/exe", "//proc/self/exe".to_owned()),
        ("/proc/<pid>/exe", format!("/proc/{}/exe", std::process::id())),
        ("/proc/thread-self/exe", "/proc/thread-self/exe".to_owned()),
        ("/proc/self/task/<tid>/exe", format!("/proc/self/task/{tid}/exe")),
    ] {
        // `realpath`, which reads the link from `/proc/<pid>/exe`.
        let realpath = std::fs::canonicalize(&path).map_err(|error| error.raw_os_error());
        let view = view(libc::AT_FDCWD, &CString::new(path).unwrap());
        views.push(format!("{name}: {realpath:?} {view:?}"));
    }
    // SAFETY: the path is a valid C string.
    let proc_self = unsafe {
        libc::open(c"/proc/self".as_ptr(), libc::O_PATH | libc::O_DIRECTORY | libc::O_CLOEXEC)
    };
    views.push(format!("exe at /proc/self: {:?}", view(proc_self, c"exe")));
    // SAFETY: `proc_self` was opened above and is closed once.
    unsafe { libc::close(proc_self) };
    // The kernel ignores the descriptor for an absolute path, even an invalid
    // one.
    let by_pid = CString::new(format!("/proc/{}/exe", std::process::id())).unwrap();
    views.push(format!("/proc/<pid>/exe at -1: {:?}", view(-1, &by_pid)));
    views
}

#[test(tokio::test)]
async fn exe_link_names_the_program() -> anyhow::Result<()> {
    let untracked = exe_views();
    track_fn!(untracked, |untracked: Vec<String>| {
        assert_eq!(exe_views(), untracked);
    })
    .await?;
    Ok(())
}

/// An `O_PATH` open of the link records a read of the program, though it
/// names a write access mode, which `O_PATH` ignores.
#[test(tokio::test)]
async fn path_open_of_exe_link_records_a_read() -> anyhow::Result<()> {
    let accesses = track_fn!((), |(): ()| {
        let flags = libc::O_PATH | libc::O_WRONLY | libc::O_CLOEXEC;
        // SAFETY: the path is a valid C string.
        let fd = unsafe { libc::open(c"/proc/self/exe".as_ptr(), flags) };
        assert!(fd >= 0, "open failed with errno {}", errno());
        // SAFETY: `fd` was opened above and is closed once.
        unsafe { libc::close(fd) };
    })
    .await?;
    assert_contains(&accesses, &std::env::current_exe()?, PathAccess::Read);
    Ok(())
}

/// `readlink("/proc/self/exe")` names the program even when the process can
/// open no more descriptors.
#[test(tokio::test)]
async fn exe_link_names_the_program_without_descriptors() -> anyhow::Result<()> {
    let program = std::fs::read_link("/proc/self/exe")?.into_os_string().into_string().unwrap();
    track_fn!(program, |program: String| {
        let mut limit = libc::rlimit { rlim_cur: 0, rlim_max: 0 };
        // SAFETY: `limit` is writable storage for an `rlimit`.
        assert_eq!(unsafe { libc::getrlimit(libc::RLIMIT_NOFILE, &raw mut limit) }, 0);
        let soft = limit.rlim_cur;
        limit.rlim_cur = 0;
        // SAFETY: `limit` is an `rlimit`.
        assert_eq!(unsafe { libc::setrlimit(libc::RLIMIT_NOFILE, &raw const limit) }, 0);
        let link = std::fs::read_link("/proc/self/exe");
        limit.rlim_cur = soft;
        // SAFETY: `limit` is an `rlimit`.
        assert_eq!(unsafe { libc::setrlimit(libc::RLIMIT_NOFILE, &raw const limit) }, 0);
        assert_eq!(link.unwrap().into_os_string().into_string().unwrap(), program);
    })
    .await?;
    Ok(())
}

/// Without procfs at `/proc` there is no `exe` link, so
/// `readlink("/proc/self/exe")` fails as it does untracked.
// Skipped on musl: the musl CI job runs in a container, which can't create
// the user namespace that hides `/proc`.
#[cfg(not(target_env = "musl"))]
#[ignore = "requires unprivileged user namespaces"]
#[test(tokio::test)]
async fn exe_link_needs_procfs() -> anyhow::Result<()> {
    track_fn!((), |(): ()| {
        // SAFETY: `getuid` and `getgid` always succeed.
        let (uid, gid) = unsafe { (libc::getuid(), libc::getgid()) };
        // SAFETY: the tracked program is single-threaded.
        let unshared = unsafe { libc::unshare(libc::CLONE_NEWUSER | libc::CLONE_NEWNS) };
        assert_eq!(unshared, 0, "unshare: {}", errno());
        std::fs::write("/proc/self/setgroups", "deny").unwrap();
        std::fs::write("/proc/self/uid_map", format!("0 {uid} 1")).unwrap();
        std::fs::write("/proc/self/gid_map", format!("0 {gid} 1")).unwrap();
        // SAFETY: the paths and the file system type are valid C strings.
        unsafe {
            let flags = libc::MS_REC | libc::MS_PRIVATE;
            assert_eq!(libc::mount(null(), c"/".as_ptr(), null(), flags, null()), 0);
            let tmpfs = c"tmpfs".as_ptr();
            assert_eq!(libc::mount(tmpfs, c"/proc".as_ptr(), tmpfs, 0, null()), 0);
        }
        let link = std::fs::read_link("/proc/self/exe");
        assert_eq!(link.unwrap_err().kind(), std::io::ErrorKind::NotFound);
    })
    .await?;
    Ok(())
}

/// `O_CREAT | O_EXCL` fails with `EEXIST` on the link itself instead of
/// following it, so it creates nothing even after the program file is gone.
#[test(tokio::test)]
async fn exclusive_create_keeps_exe_link() -> anyhow::Result<()> {
    track_fn!((), |(): ()| {
        let copy = std::env::temp_dir().join(format!("proc_self_exe-{}", std::process::id()));
        std::fs::copy("/proc/self/exe", &copy).unwrap();
        let path = CString::new(copy.as_os_str().as_bytes()).unwrap();
        let copy = copy.into_os_string().into_string().unwrap();
        let create = command_for_fn!(copy, |copy: String| {
            std::fs::remove_file(&copy).unwrap();
            let flags = libc::O_RDONLY | libc::O_CREAT | libc::O_EXCL | libc::O_CLOEXEC;
            // SAFETY: the path is a valid C string.
            let fd = unsafe { libc::open(c"/proc/self/exe".as_ptr(), flags, 0o600) };
            assert_eq!((fd, errno()), (-1, libc::EEXIST));
            assert!(!std::path::Path::new(&copy).exists());
        });
        // SAFETY: `path` is a valid C string, and `exec_with` passes
        // NULL-terminated arrays of valid C strings.
        exec_with(&create.args, |argv, envp| unsafe {
            libc::execve(path.as_ptr(), argv, envp).into()
        });
    })
    .await?;
    Ok(())
}

/// Execs the test binary with `args`, from `command_for_fn!`, by calling
/// `exec` with `argv` and `envp`.
fn exec_with(
    args: &[OsString],
    exec: impl FnOnce(*const *const c_char, *const *const c_char) -> c_long,
) -> ! {
    let args: Vec<CString> = args.iter().map(|arg| CString::new(arg.as_bytes()).unwrap()).collect();
    let pointers: Vec<*const c_char> = once(c"exe".as_ptr())
        .chain(args.iter().map(|arg| arg.as_ptr()))
        .chain(once(null()))
        .collect();
    let envp = [null::<c_char>()];
    exec(pointers.as_ptr(), envp.as_ptr());
    panic!("exec failed with errno {}", errno());
}

/// `fexecve(open("/proc/self/exe"))`, then `execve("/proc/<pid>/exe")`, each
/// run the program again. `AT_SYMLINK_NOFOLLOW` refuses the link with `ELOOP`,
/// whatever the descriptor, which the kernel ignores for an absolute path.
#[test(tokio::test)]
async fn exec_through_exe_link_runs_the_program() -> anyhow::Result<()> {
    track_fn!((), |(): ()| {
        let argv = [c"exe".as_ptr(), null()];
        let envp = [null::<c_char>()];
        for dirfd in [libc::AT_FDCWD, -1] {
            // SAFETY: the path is a valid C string, and `argv` and `envp` are
            // NULL-terminated arrays of valid C strings.
            let ret = unsafe {
                libc::syscall(
                    libc::SYS_execveat,
                    dirfd,
                    c"/proc/self/exe".as_ptr(),
                    argv.as_ptr(),
                    envp.as_ptr(),
                    libc::AT_SYMLINK_NOFOLLOW,
                )
            };
            assert_eq!((ret, errno()), (-1, libc::ELOOP));
        }

        let by_pid = command_for_fn!((), |(): ()| {
            let done = command_for_fn!((), |(): ()| {});
            let path = CString::new(format!("/proc/{}/exe", std::process::id())).unwrap();
            // SAFETY: `path` is a valid C string, and `exec_with` passes
            // NULL-terminated arrays of valid C strings.
            exec_with(&done.args, |argv, envp| unsafe {
                libc::execve(path.as_ptr(), argv, envp).into()
            });
        });
        // SAFETY: the path is a valid C string.
        let fd = unsafe { libc::open(c"/proc/self/exe".as_ptr(), libc::O_RDONLY) };
        assert!(fd >= 0, "open failed with errno {}", errno());
        // glibc's `fexecve` calls `execveat` with an empty path, which the
        // CI's glibc 2.17 lacks a wrapper for.
        // SAFETY: the path is a valid C string, and `exec_with` passes
        // NULL-terminated arrays of valid C strings.
        exec_with(&by_pid.args, |argv, envp| unsafe {
            libc::syscall(libc::SYS_execveat, fd, c"".as_ptr(), argv, envp, libc::AT_EMPTY_PATH)
        });
    })
    .await?;
    Ok(())
}
