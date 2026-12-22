//! A tracked program may install a seccomp filter of its own that traps
//! syscalls into its `SIGSYS` handler, as browser sandboxes do. Its handler
//! must run, the paths of the syscalls it handles must still be recorded,
//! and the tracker's own syscalls must survive the filter, also after an
//! exec, which keeps the filter.
//!
//! Each case runs in a forked child, so the filter stays out of the test's
//! own process.
#![cfg(target_os = "linux")]

mod test_utils;

use std::{
    ffi::{CString, c_int, c_void},
    fs,
    mem::offset_of,
    os::unix::ffi::OsStrExt as _,
    ptr::null,
};

use fspy::PathAccess;
use test_log::test;
use test_utils::assert_contains;

/// Installs a filter that traps `trapped` into the `SIGSYS` handler.
fn install_filter(trapped: libc::c_long) {
    let nr = u32::try_from(offset_of!(libc::seccomp_data, nr)).unwrap();
    let ld = u16::try_from(libc::BPF_LD | libc::BPF_W | libc::BPF_ABS).unwrap();
    let jeq = u16::try_from(libc::BPF_JMP | libc::BPF_JEQ | libc::BPF_K).unwrap();
    let ret = u16::try_from(libc::BPF_RET | libc::BPF_K).unwrap();
    let mut filter = [
        libc::sock_filter { code: ld, jt: 0, jf: 0, k: nr },
        libc::sock_filter { code: jeq, jt: 0, jf: 1, k: u32::try_from(trapped).unwrap() },
        libc::sock_filter { code: ret, jt: 0, jf: 0, k: libc::SECCOMP_RET_TRAP },
        libc::sock_filter { code: ret, jt: 0, jf: 0, k: libc::SECCOMP_RET_ALLOW },
    ];
    let program =
        libc::sock_fprog { len: u16::try_from(filter.len()).unwrap(), filter: filter.as_mut_ptr() };
    // SAFETY: `program` points at `filter`, which outlives the calls.
    unsafe {
        assert_eq!(libc::prctl(libc::PR_SET_NO_NEW_PRIVS, 1, 0, 0, 0), 0);
        assert_eq!(
            libc::syscall(libc::SYS_seccomp, libc::SECCOMP_SET_MODE_FILTER, 0, &raw const program),
            0
        );
    }
}

/// A `SIGSYS` handler that fails the trapped syscall with `EACCES`, like a
/// sandbox broker that refuses a path.
extern "C" fn deny(_signal: c_int, _info: *mut libc::siginfo_t, context: *mut c_void) {
    let result = -i64::from(libc::EACCES);
    // SAFETY: the kernel passes the interrupted context, whose result
    // register the trapped syscall returns.
    unsafe {
        let context = &mut *context.cast::<libc::ucontext_t>();
        #[cfg(target_arch = "x86_64")]
        {
            context.uc_mcontext.gregs[usize::try_from(libc::REG_RAX).unwrap()] = result;
        }
        #[cfg(target_arch = "aarch64")]
        {
            context.uc_mcontext.regs[0] = result.cast_unsigned();
        }
    }
}

/// Runs `body` in a forked child and returns its exit code, or 128 plus the
/// signal that killed it.
fn in_child(body: impl FnOnce() -> c_int) -> c_int {
    // SAFETY: the child runs `body` and exits without returning.
    let pid = unsafe { libc::fork() };
    if pid == 0 {
        // SAFETY: `_exit` takes any status.
        unsafe { libc::_exit(body()) };
    }
    let mut status = 0;
    // SAFETY: `pid` is this process's child, and `status` is writable.
    assert_eq!(unsafe { libc::waitpid(pid, &raw mut status, 0) }, pid);
    if libc::WIFEXITED(status) { libc::WEXITSTATUS(status) } else { 128 + libc::WTERMSIG(status) }
}

#[test(tokio::test)]
async fn path_handled_by_own_filter_is_recorded() -> anyhow::Result<()> {
    let dir = tempfile::tempdir()?;
    let path = dir.path().join("denied");
    let path_arg = path.to_str().unwrap().to_owned();
    let accesses = track_fn!(path_arg, |path: String| {
        let status = in_child(|| {
            // SAFETY: an all-zero `sigaction` is valid, and `action` sets
            // a `SA_SIGINFO` handler with the signature it needs.
            unsafe {
                let mut action: libc::sigaction = core::mem::zeroed();
                action.sa_sigaction = deny as *const () as usize;
                action.sa_flags = libc::SA_SIGINFO;
                assert_eq!(
                    libc::sigaction(libc::SIGSYS, &raw const action, core::ptr::null_mut()),
                    0
                );
            }
            install_filter(libc::SYS_openat);
            let path = CString::new(path).unwrap();
            // Call `openat` itself: musl's `open` issues `open` on x86-64,
            // which the filter doesn't trap.
            // SAFETY: `path` is a C string.
            let fd = unsafe { libc::openat(libc::AT_FDCWD, path.as_ptr(), libc::O_RDONLY) };
            let error = std::io::Error::last_os_error();
            c_int::from(fd != -1 || error.raw_os_error() != Some(libc::EACCES))
        });
        assert_eq!(status, 0, "the program's own handler denies the open");
    })
    .await?;
    assert_contains(&accesses, &path, PathAccess::Read);
    Ok(())
}

#[test(tokio::test)]
async fn tracker_syscall_trapped_after_exec() -> anyhow::Result<()> {
    let dir = tempfile::tempdir()?;
    fs::write(dir.path().join("file"), "content")?;
    let dir_arg = dir.path().to_str().unwrap().to_owned();
    track_fn!(dir_arg, |dir: String| {
        let status = in_child(|| {
            // The tracker resolves the relative path that `cat` opens with
            // `getcwd`, which the filter traps. After the exec, `SIGSYS` has
            // its default action, which must not kill `cat`.
            std::env::set_current_dir(&dir).unwrap();
            install_filter(libc::SYS_getcwd);
            let cat = CString::new(b"/bin/cat".as_slice()).unwrap();
            let file = CString::new(std::ffi::OsStr::new("file").as_bytes()).unwrap();
            let devnull = CString::new(b"/dev/null".as_slice()).unwrap();
            // SAFETY: the arguments are C strings and a NULL-terminated
            // array of them.
            unsafe {
                let fd = libc::open(devnull.as_ptr(), libc::O_WRONLY);
                libc::dup2(fd, 1);
                let argv = [cat.as_ptr(), file.as_ptr(), null()];
                libc::execv(cat.as_ptr(), argv.as_ptr());
            }
            127
        });
        assert_eq!(status, 0, "cat runs under the program's inherited filter");
    })
    .await?;
    Ok(())
}
