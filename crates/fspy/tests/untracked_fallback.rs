//! Tests for Linux untracked fallback and authentic exec errors:
//! - When `seccomp` is blocked by an outer sandbox, `fspy` runs commands
//!   untracked and reports `Err(UntrackedReason::Incomplete)` rather than failing every
//!   spawn.
//! - Authentic exec errors (such as `ENOEXEC` on a script without a `#!` line)
//!   propagate normally and keep the trace complete.
#![cfg(target_os = "linux")]

use std::{
    fs::{self, Permissions},
    mem::offset_of,
    os::unix::fs::PermissionsExt as _,
    process::Stdio,
};

use fspy::UntrackedReason;
use linux_raw_sys::{
    errno::{EIO, EPERM},
    prctl::PR_SET_NO_NEW_PRIVS,
    ptrace::{
        BPF_ABS, BPF_JEQ, BPF_JMP, BPF_K, BPF_LD, BPF_RET, BPF_W, SECCOMP_RET_ALLOW,
        SECCOMP_RET_DATA, SECCOMP_RET_ERRNO, SECCOMP_SET_MODE_FILTER, seccomp_data, sock_filter,
        sock_fprog,
    },
};
use syscalls::Sysno;
use test_log::test;
use tokio::io::AsyncReadExt as _;
use tokio_util::sync::CancellationToken;
use vt_subprocess_test::command_for_fn;

/// An authentic exec error (`ENOEXEC` for a script without a `#!` line) keeps
/// its errno and leaves the trace complete so `/bin/sh` runs the script itself,
/// as it does without tracking.
#[test(tokio::test)]
async fn exec_errors_are_not_reported_as_lost() {
    let dir = tempfile::tempdir().expect("failed to create temp dir");
    let script = dir.path().join("fspy-script-without-shebang");
    fs::write(&script, "exit 0\n").expect("failed to write the script");
    fs::set_permissions(&script, Permissions::from_mode(0o755))
        .expect("failed to set permissions on the script");

    let mut command = fspy::Command::new("/bin/sh");
    command.arg("-c").arg(script.as_os_str()).stdin(Stdio::null());
    let tracked = command.spawn(CancellationToken::new()).await.expect("failed to spawn /bin/sh");
    let termination = tracked.wait_handle.await.expect("failed to wait for /bin/sh");
    assert!(termination.status.success(), "the script without a shebang did not run");
    assert!(
        termination.path_accesses.is_ok(),
        "an authentic exec error was reported as an untracked exec"
    );
}

/// When an outer sandbox blocks `SYS_seccomp` with `EPERM`, `fspy` detects
/// this during initialization, runs spawned commands untracked, and reports
/// `Err(UntrackedReason::Incomplete)` so callers do not cache partial traces.
#[test]
fn seccomp_blocked_sandbox_falls_back_to_untracked() {
    let cmd = command_for_fn!((), |()| {
        #[expect(
            clippy::cast_possible_truncation,
            reason = "cBPF opcodes and offsets fit in u16/u32"
        )]
        let filter = [
            sock_filter {
                code: (BPF_LD | BPF_W | BPF_ABS) as u16,
                jt: 0,
                jf: 0,
                k: offset_of!(seccomp_data, nr) as u32,
            },
            sock_filter {
                code: (BPF_JMP | BPF_JEQ | BPF_K) as u16,
                jt: 0,
                jf: 1,
                k: Sysno::seccomp as u32,
            },
            sock_filter {
                code: (BPF_RET | BPF_K) as u16,
                jt: 0,
                jf: 0,
                k: SECCOMP_RET_ERRNO | (EPERM & SECCOMP_RET_DATA),
            },
            sock_filter { code: (BPF_RET | BPF_K) as u16, jt: 0, jf: 0, k: SECCOMP_RET_ALLOW },
        ];
        let prog = sock_fprog { len: 4, filter: filter.as_ptr().cast_mut() };
        // SAFETY: installs a valid 4-instruction seccomp filter on this test subprocess.
        unsafe {
            syscalls::syscall!(Sysno::prctl, PR_SET_NO_NEW_PRIVS, 1, 0, 0, 0).unwrap();
            syscalls::syscall!(Sysno::seccomp, SECCOMP_SET_MODE_FILTER, 0, &raw const prog)
                .unwrap();
        }

        let rt = tokio::runtime::Builder::new_current_thread().enable_all().build().unwrap();
        rt.block_on(async {
            let mut command = fspy::Command::new("/bin/echo");
            command.arg("sandbox-ok").stdout(Stdio::piped()).stdin(Stdio::null());
            let mut tracked = command
                .spawn(CancellationToken::new())
                .await
                .expect("sandboxed spawn should fall back untracked");
            let mut stdout = Vec::new();
            tracked.stdout.take().unwrap().read_to_end(&mut stdout).await.unwrap();
            let termination = tracked.wait_handle.await.unwrap();
            assert!(termination.status.success());
            assert_eq!(stdout, b"sandbox-ok\n");
            assert_eq!(termination.path_accesses.err(), Some(UntrackedReason::Incomplete));
        });
    });

    let output = std::process::Command::from(cmd).output().expect("failed to run sandbox test");
    assert!(
        output.status.success(),
        "sandboxed subprocess failed: stdout={}, stderr={}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr),
    );
}

/// When a descriptor-relative path can't be resolved (here because the program
/// fails `readlinkat`, which resolving its directory descriptor needs, with
/// `EIO`), the access still happens, so the trace is reported incomplete
/// instead of complete without it.
#[test(tokio::test)]
async fn unresolvable_relative_path_reports_tracking_incomplete() {
    let dir = tempfile::tempdir().expect("failed to create temp dir");
    fs::write(dir.path().join("input"), "data").expect("failed to write input");
    let cmd = command_for_fn!(dir.path().to_str().unwrap().to_owned(), |dir: String| {
        use std::os::fd::AsRawFd as _;

        let dir = fs::File::open(dir).unwrap();
        deny_syscalls(&[(Sysno::readlinkat, EIO)]);
        // SAFETY: valid directory descriptor and NUL-terminated relative path.
        let fd = unsafe { libc::openat(dir.as_raw_fd(), c"input".as_ptr(), libc::O_RDONLY) };
        assert!(fd >= 0, "openat(dirfd, input) failed");
    });
    let tracked = fspy::Command::from(cmd)
        .spawn(CancellationToken::new())
        .await
        .expect("failed to spawn the child");
    let termination = tracked.wait_handle.await.expect("failed to wait for the child");
    assert!(termination.status.success(), "the child failed: {:?}", termination.status);
    assert!(matches!(termination.path_accesses, Err(UntrackedReason::Incomplete)));
}

/// A sandbox that answers filesystem syscalls with `EPERM`, as Chromium's
/// renderer policy does, also denies the lookups that resolve relative paths
/// and descriptors. The program's own path lookups fail the same way, so the
/// trace stays complete instead of reporting a loss.
#[test(tokio::test)]
async fn sandbox_denied_lookups_keep_the_trace_complete() {
    let dir = tempfile::tempdir().expect("failed to create temp dir");
    fs::write(dir.path().join("input"), "data").expect("failed to write input");
    let cmd = command_for_fn!(dir.path().to_str().unwrap().to_owned(), |dir: String| {
        use std::os::fd::AsRawFd as _;

        std::env::set_current_dir(dir).unwrap();
        let file = fs::File::open("input").unwrap();
        deny_syscalls(&[
            (Sysno::getcwd, EPERM),
            (Sysno::openat, EPERM),
            (Sysno::readlinkat, EPERM),
        ]);
        // SAFETY: NUL-terminated relative path.
        let fd = unsafe { libc::openat(libc::AT_FDCWD, c"input".as_ptr(), libc::O_RDONLY) };
        let err = std::io::Error::last_os_error();
        assert!(fd < 0 && err.raw_os_error() == Some(EPERM.cast_signed()), "{err}");
        let mut stat = std::mem::MaybeUninit::<libc::stat>::uninit();
        // SAFETY: open descriptor, empty NUL-terminated path, writable `stat`.
        let rc = unsafe {
            libc::fstatat(file.as_raw_fd(), c"".as_ptr(), stat.as_mut_ptr(), libc::AT_EMPTY_PATH)
        };
        assert_eq!(rc, 0, "{}", std::io::Error::last_os_error());
    });
    let tracked = fspy::Command::from(cmd)
        .spawn(CancellationToken::new())
        .await
        .expect("failed to spawn the child");
    let termination = tracked.wait_handle.await.expect("failed to wait for the child");
    assert!(termination.status.success(), "the child failed: {:?}", termination.status);
    assert!(termination.path_accesses.is_ok(), "sandbox-denied lookups were reported as a loss");
}

/// Installs a seccomp filter that fails each listed syscall with its errno
/// and allows every other one.
#[expect(clippy::cast_possible_truncation, reason = "cBPF opcodes and offsets fit in u16/u32")]
fn deny_syscalls(denied: &[(Sysno, u32)]) {
    let load_nr = sock_filter {
        code: (BPF_LD | BPF_W | BPF_ABS) as u16,
        jt: 0,
        jf: 0,
        k: offset_of!(seccomp_data, nr) as u32,
    };
    let mut filter = vec![load_nr];
    for &(sysno, errno) in denied {
        filter.push(sock_filter {
            code: (BPF_JMP | BPF_JEQ | BPF_K) as u16,
            jt: 0,
            jf: 1,
            k: sysno as u32,
        });
        filter.push(sock_filter {
            code: (BPF_RET | BPF_K) as u16,
            jt: 0,
            jf: 0,
            k: SECCOMP_RET_ERRNO | (errno & SECCOMP_RET_DATA),
        });
    }
    filter.push(sock_filter { code: (BPF_RET | BPF_K) as u16, jt: 0, jf: 0, k: SECCOMP_RET_ALLOW });
    let prog =
        sock_fprog { len: u16::try_from(filter.len()).unwrap(), filter: filter.as_mut_ptr() };
    // SAFETY: installs a valid seccomp filter on this tracked process, which
    // already runs with `no_new_privs`.
    unsafe {
        syscalls::syscall!(Sysno::prctl, PR_SET_NO_NEW_PRIVS, 1, 0, 0, 0).unwrap();
        syscalls::syscall!(Sysno::seccomp, SECCOMP_SET_MODE_FILTER, 0, &raw const prog).unwrap();
    }
}

/// An exec whose relative path can't be resolved (here under a working
/// directory longer than `PATH_MAX`) still runs, and the trace is reported
/// incomplete instead of complete without the executable.
#[test(tokio::test)]
async fn unresolvable_exec_path_reports_tracking_incomplete() {
    const DEPTH: usize = 30; // 30 nested 200-byte components exceed `PATH_MAX`.
    let component = "d".repeat(200);
    let dir = tempfile::tempdir().expect("failed to create temp dir");
    // Build the tree untracked; tracked `mkdir`s there would report a loss too.
    let args = (dir.path().to_str().unwrap().to_owned(), component);
    let build = command_for_fn!(args.clone(), |(dir, component): (String, String)| {
        std::env::set_current_dir(dir).unwrap();
        for _ in 0..DEPTH {
            fs::create_dir(&component).unwrap();
            std::env::set_current_dir(&component).unwrap();
        }
        std::os::unix::fs::symlink("/bin/true", "child").unwrap();
    });
    let status = std::process::Command::from(build).status().expect("failed to build the tree");
    assert!(status.success());

    let cmd = command_for_fn!(args, |(dir, component): (String, String)| {
        // `chdir` isn't tracked, so only the exec below meets the deep cwd.
        std::env::set_current_dir(dir).unwrap();
        for _ in 0..DEPTH {
            std::env::set_current_dir(&component).unwrap();
        }
        // SAFETY: `fork` is followed by `execv` or `_exit` in the child.
        let pid = unsafe { libc::fork() };
        if pid == 0 {
            // busybox `true` (Alpine) picks its applet from `argv[0]`.
            let argv = [c"true".as_ptr(), std::ptr::null()];
            // SAFETY: valid NUL-terminated path and NULL-terminated argv.
            unsafe { libc::execv(c"./child".as_ptr(), argv.as_ptr()) };
            // SAFETY: the exec failed; end the forked child.
            unsafe { libc::_exit(127) };
        }
        let mut status = 0;
        // SAFETY: `pid` is our child and `status` is writable.
        assert_eq!(unsafe { libc::waitpid(pid, &raw mut status, 0) }, pid);
        assert!(libc::WIFEXITED(status) && libc::WEXITSTATUS(status) == 0, "{status:#x}");
    });
    let tracked = fspy::Command::from(cmd)
        .spawn(CancellationToken::new())
        .await
        .expect("failed to spawn the deep-cwd child");
    let termination = tracked.wait_handle.await.expect("failed to wait for the deep-cwd child");
    assert!(termination.status.success(), "the deep-cwd child failed: {:?}", termination.status);
    assert!(matches!(termination.path_accesses, Err(UntrackedReason::Incomplete)));
}

/// After the working directory is unlinked, a relative access through `..`
/// still succeeds while its path can't be resolved, so the trace is reported
/// incomplete.
#[test(tokio::test)]
async fn access_from_deleted_cwd_reports_tracking_incomplete() {
    let dir = tempfile::tempdir().expect("failed to create temp dir");
    fs::write(dir.path().join("input"), "data").expect("failed to write input");
    let cmd = command_for_fn!(dir.path().to_str().unwrap().to_owned(), |dir: String| {
        std::env::set_current_dir(dir).unwrap();
        fs::create_dir("gone").unwrap();
        std::env::set_current_dir("gone").unwrap();
        fs::remove_dir("../gone").unwrap();
        assert_eq!(fs::read("../input").unwrap(), b"data");
    });
    let tracked = fspy::Command::from(cmd)
        .spawn(CancellationToken::new())
        .await
        .expect("failed to spawn the child");
    let termination = tracked.wait_handle.await.expect("failed to wait for the child");
    assert!(termination.status.success(), "the child failed: {:?}", termination.status);
    assert!(matches!(termination.path_accesses, Err(UntrackedReason::Incomplete)));
}

/// A relative `TMPDIR` names the launcher relative to the parent's directory,
/// so tracked processes that change directory keep executing commands.
#[test]
fn relative_temp_dir_survives_cd_in_tracked_process() {
    let tmp_dir = tempfile::tempdir().expect("failed to create temp dir");
    let cmd = command_for_fn!(tmp_dir.path().to_str().unwrap().to_owned(), |dir: String| {
        std::env::set_current_dir(&dir).unwrap();
        fs::create_dir("relativetmp").unwrap();
        fs::create_dir("child").unwrap();
        // SAFETY: this test subprocess is still single-threaded, and `fspy`
        // reads `TMPDIR` only on first spawn.
        unsafe { std::env::set_var("TMPDIR", "relativetmp") };

        let rt = tokio::runtime::Builder::new_current_thread().enable_all().build().unwrap();
        rt.block_on(async {
            let mut command = fspy::Command::new("/bin/sh");
            command.args(["-c", "cd child && /bin/true"]).stdin(Stdio::null());
            let tracked = command.spawn(CancellationToken::new()).await.unwrap();
            let termination = tracked.wait_handle.await.unwrap();
            assert!(termination.status.success(), "{:?}", termination.status);
        });
    });

    let output = std::process::Command::from(cmd).output().expect("failed to run TMPDIR test");
    assert!(
        output.status.success(),
        "relative TMPDIR subprocess failed: stdout={}, stderr={}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr),
    );
}
