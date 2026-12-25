use std::{ffi::CString, io, os::unix::ffi::OsStrExt as _, path::PathBuf, process};

use fspy_artifact::{Artifact, artifact};
use fspy_exec::ExecResolveConfig;
use fspy_os::{CWD, OwnedFd};
use fspy_protocol::{
    access::{self, AccessSender, PathAccess},
    linux::{ExecName, LAUNCH_ENV_NAME, Launch, LaunchMode},
    probe::{PROBE_DIRFD, PROBE_FLAGS, PROBE_MODE, PROBE_REPLY},
};

use crate::{ChildProcess, Command, Tracker, error::SpawnError};

/// Copies `path` into a C string, failing like `execve` for one with a NUL
/// inside.
fn c_string(path: &[u8]) -> Result<CString, SpawnError> {
    CString::new(path).map_err(|_| SpawnError::OsSpawn(io::Error::from_raw_os_error(libc::EINVAL)))
}

const LAUNCHER: Artifact = artifact!("fspy_preload", "CARGO_BIN_FILE_FSPY_PRELOAD_LINUX");

/// Returns whether the current process is already traced by an outer fspy
/// session, whose `SIGSYS` handler answers the probe.
pub fn is_traced_by_outer_fspy() -> bool {
    // Clear `errno` before probing: on glibc >= 2.33, `faccessat` calls
    // `SYS_faccessat2` and checks `ret == 0 || errno != ENOSYS` before
    // returning `ret`. A positive return leaves `errno` untouched, so a stale
    // `ENOSYS` would trigger a fallback to `SYS_faccessat`.
    nix::errno::Errno::clear();
    // SAFETY: `c""` is a valid NUL-terminated C string; an active outer fspy
    // tracer intercepts the sentinel arguments and returns `PROBE_REPLY`, while
    // the kernel otherwise rejects the invalid descriptor/mode with `-1`.
    let ret = unsafe { libc::faccessat(PROBE_DIRFD, c"".as_ptr(), PROBE_MODE, PROBE_FLAGS) };
    ret == PROBE_REPLY
}

#[derive(Debug)]
pub struct SpyImpl {
    launcher_path: PathBuf,
}

impl SpyImpl {
    /// Initialize the fs access spy by writing the launcher on disk, in the
    /// current user's own `fspy` folder in the system temp dir.
    pub fn init() -> io::Result<Self> {
        let launcher_path = LAUNCHER.materialize().executable().at_user_temp_dir("fspy")?;
        // Tracked processes exec the launcher by this path from any directory.
        Ok(Self { launcher_path: std::path::absolute(launcher_path.as_path())? })
    }

    pub(crate) fn spawn<C: ChildProcess>(
        &self,
        mut command: Command,
        tracker: &Tracker,
        sender: AccessSender,
        spawn: impl FnOnce(process::Command) -> io::Result<C>,
    ) -> Result<C, SpawnError> {
        // Record what resolving the program reads in the run's channel, as
        // the launcher does for the execs it traps.
        let mut exec = command.get_exec().map_err(SpawnError::OsSpawn)?;
        // The kernel names the process after the path it execs, before
        // resolving `#!`.
        let exec_path = c_string(&exec.program)?;
        let dir = command.open_current_dir().map_err(SpawnError::OsSpawn)?;
        // Fails as `execve` would, since the kernel only execs the launcher:
        // the launcher could no longer report an error to this spawn. The
        // launcher opens the program by path again rather than inheriting
        // this file: clearing its close-on-exec flag in the child only would
        // take a `pre_exec`, which makes std `fork` instead of `posix_spawn`.
        exec.resolve(
            |path| sender.send(&PathAccess::Read(access::Path::from_bytes(path))),
            // `Command::spawn` has already resolved the program against `PATH`.
            ExecResolveConfig::search_path_disabled()
                .with_cwd(dir.as_ref().map_or(CWD, OwnedFd::as_fd)),
        )
        .map_err(|error| SpawnError::OsSpawn(io::Error::from_raw_os_error(error.raw_os_error())))?;
        drop(sender);

        let bump: bump_scope::Bump = bump_scope::Bump::new();
        let c_program = c_string(&exec.program)?;
        let launch = Launch {
            mode: LaunchMode::Root,
            channel: tracker.conf(),
            program: c_program.as_c_str().into(),
            exec_name: ExecName::Path(exec_path.as_c_str().into()),
        }
        .encode_in(&bump);
        exec.envs.push((LAUNCH_ENV_NAME.to_vec(), Some(launch.to_vec())));
        exec.program = self.launcher_path.as_os_str().as_bytes().to_vec();
        command.set_exec(exec);
        command.env("FSPY", "1");

        spawn(command.into_std_command()).map_err(SpawnError::OsSpawn)
    }
}
