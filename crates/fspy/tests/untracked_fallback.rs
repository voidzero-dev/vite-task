//! Tests for the untracked-exec fallback: when the preload cannot install
//! the seccomp filter, the exec must proceed untracked and the run must be
//! reported as incompletely tracked (so it is not cached), rather than
//! every spawn failing. Skipped on musl: no preload library exists there.
#![cfg(all(target_os = "linux", not(target_env = "musl")))]

use std::{
    ffi::OsStr,
    fs::{self, Permissions},
    os::unix::{ffi::OsStrExt as _, fs::PermissionsExt as _},
    path::{Path, PathBuf},
    process::Command,
};

use allocator_api2::alloc::Global;
use fspy_seccomp_unotify::payload::SeccompPayload;
use fspy_shared::ipc::{AccessCloseError, AccessReceiver, IpcStr, TrackingLoss, access_channel};
use fspy_shared_unix::payload::{Payload, encode_payload};

use crate::test_utils::test_bin_path;

mod test_utils;

/// The preload cdylib, built as a dependency of this crate.
const PRELOAD_CDYLIB: &str = env!("CARGO_CDYLIB_FILE_FSPY_PRELOAD_UNIX");

/// Attaches the preload with a seccomp payload whose install always fails,
/// without clearing existing environment variables.
fn attach_failing_seccomp_preload(command: &mut Command) -> AccessReceiver<Global> {
    let receiver = access_channel(1 << 30, Global).unwrap();
    {
        let preload_path: &IpcStr = Path::new(PRELOAD_CDYLIB).into();
        let payload = Payload {
            ipc_channel_conf: receiver.conf(),
            preload_path,
            seccomp_payload: SeccompPayload::unreachable(
                b"/nonexistent/fspy-unreachable-supervisor".to_vec(),
            ),
        };
        let bump = bumpalo::Bump::new();
        let encoded = encode_payload(payload, &bump);
        command
            .env("LD_PRELOAD", PRELOAD_CDYLIB)
            .env("FSPY_PAYLOAD", OsStr::from_bytes(encoded.encoded_string.as_ref()));
    }
    receiver
}

/// Clears `command`'s environment and preloads fspy into it with a seccomp
/// payload whose install always fails. Returns the channel the preload
/// reports to.
fn preload_with_failing_seccomp(command: &mut Command) -> AccessReceiver<Global> {
    command.env_clear();
    attach_failing_seccomp_preload(command)
}

/// A static binary exec'd from a traced process needs the preload's inline
/// seccomp install. When that install fails (here: the payload's empty
/// filter, which the kernel refuses), the binary must still run — untracked
/// — and the channel must report the loss.
#[test]
fn static_binary_runs_untracked_when_injection_fails() {
    let mut command = Command::new("/bin/sh");
    let receiver = preload_with_failing_seccomp(&mut command);
    let output = command
        .arg("-c")
        .arg(format!("exec {} stat /hello", test_bin_path().display()))
        .output()
        .expect("failed to spawn the shell");
    assert!(
        output.status.success(),
        "the static binary did not run: {}",
        String::from_utf8_lossy(&output.stderr)
    );

    let Err(AccessCloseError::Reported(report)) = receiver.close() else {
        panic!("the channel did not report the untracked exec");
    };
    let TrackingLoss::SeccompInstallFailed { program, errno } = report.decode() else {
        panic!("unexpected tracking loss variant");
    };
    assert_eq!(program, IpcStr::from_bytes(test_bin_path().as_os_str().as_bytes()));
    assert_ne!(errno, 0);
}

/// The untracked fallback must replay the interposed call as it was made,
/// not as `execve`. GNU `env` runs its command through `execvp`, so a bare
/// program name found only on `PATH` still runs when injection fails;
/// forwarding it to `execve` would fail with `ENOENT` instead.
#[test]
fn execvp_fallback_keeps_path_search() {
    let test_bin = test_bin_path();
    let mut command = Command::new("/usr/bin/env");
    let receiver = preload_with_failing_seccomp(&mut command);
    let output = command
        .arg(test_bin.file_name().unwrap())
        .arg("stat")
        .arg("/hello")
        .env("PATH", test_bin.parent().unwrap())
        .current_dir("/")
        .output()
        .expect("failed to spawn env");
    assert!(
        output.status.success(),
        "the execvp fallback lost its PATH search: {}",
        String::from_utf8_lossy(&output.stderr)
    );

    let Err(AccessCloseError::Reported(report)) = receiver.close() else {
        panic!("the channel did not report the untracked exec");
    };
    let TrackingLoss::SeccompInstallFailed { program, errno } = report.decode() else {
        panic!("unexpected tracking loss variant");
    };
    assert_eq!(program, IpcStr::from_bytes(test_bin_path().as_os_str().as_bytes()));
    assert_ne!(errno, 0);
}

/// The `posix_spawn` interposer runs the seccomp install inside a scoped
/// thread; when that install fails, it must fall back to spawning untracked
/// and report the resolved program path and errno.
#[test]
fn posix_spawn_runs_untracked_when_injection_fails() {
    let test_bin = test_bin_path();
    let mut command = Command::from(vt_subprocess_test::command_for_fn!(
        test_bin.as_os_str().as_bytes().to_vec(),
        |test_bin_bytes: Vec<u8>| {
            use std::{ffi::CString, ptr};

            let prog = CString::new(test_bin_bytes).unwrap();
            let subcommand = CString::new("stat").unwrap();
            let target_path = CString::new("/hello").unwrap();
            let mut argv = [
                prog.as_ptr().cast_mut(),
                subcommand.as_ptr().cast_mut(),
                target_path.as_ptr().cast_mut(),
                ptr::null_mut(),
            ];
            let mut envp = [ptr::null_mut()];
            let mut pid: libc::pid_t = 0;
            // SAFETY: all pointers are valid NUL-terminated C strings and
            // NULL-terminated arrays for the duration of `posix_spawn`.
            let ret = unsafe {
                libc::posix_spawn(
                    &raw mut pid,
                    prog.as_ptr(),
                    ptr::null(),
                    ptr::null(),
                    argv.as_mut_ptr(),
                    envp.as_mut_ptr(),
                )
            };
            assert_eq!(ret, 0, "posix_spawn failed with {ret}");

            let mut status: libc::c_int = 0;
            // SAFETY: `pid` is the child created above and `status` is writable.
            let waited = unsafe { libc::waitpid(pid, &raw mut status, 0) };
            assert_eq!(waited, pid);
            assert!(libc::WIFEXITED(status) && libc::WEXITSTATUS(status) == 0);
        }
    ));
    let receiver = attach_failing_seccomp_preload(&mut command);
    let output = command.output().expect("failed to spawn helper");
    assert!(
        output.status.success(),
        "the posix_spawn fallback did not run: {}",
        String::from_utf8_lossy(&output.stderr)
    );

    let Err(AccessCloseError::Reported(report)) = receiver.close() else {
        panic!("the channel did not report the untracked posix_spawn");
    };
    let TrackingLoss::SeccompInstallFailed { program, errno } = report.decode() else {
        panic!("unexpected tracking loss variant");
    };
    assert_eq!(program, IpcStr::from_bytes(test_bin.as_os_str().as_bytes()));
    assert_ne!(errno, 0);
}

/// Only a failed seccomp install takes the untracked path. An exec that
/// fails the way the real exec would, here `ENOEXEC` for a script without a
/// `#!` line, keeps its errno and leaves the trace complete. `sh` then runs
/// the script itself, as it does without tracking.
#[test]
fn exec_errors_are_not_reported_as_lost() {
    let script = PathBuf::from(env!("CARGO_TARGET_TMPDIR")).join("fspy-script-without-shebang");
    fs::write(&script, "exit 0\n").expect("failed to write the script");
    fs::set_permissions(&script, Permissions::from_mode(0o755))
        .expect("failed to set permissions on the script");

    let mut command = Command::new("/bin/sh");
    let receiver = preload_with_failing_seccomp(&mut command);
    let output =
        command.arg("-c").arg(script.as_os_str()).output().expect("failed to spawn the shell");
    assert!(
        output.status.success(),
        "the script without a shebang did not run: {}",
        String::from_utf8_lossy(&output.stderr)
    );

    assert!(receiver.close().is_ok(), "an authentic exec error was reported as an untracked exec");
}
