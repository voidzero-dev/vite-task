mod file_actions;
mod macos_artifacts;

use std::{ffi::OsStr, io, os::unix::ffi::OsStrExt as _, path::PathBuf};

use file_actions::verify_file_actions_layout;
use fspy_artifact::{Artifact, artifact};
use fspy_exec::ExecResolveConfig;
use fspy_os::{CWD, OwnedFd};
use fspy_protocol::{
    access::{self, AccessSender, PathAccess},
    macos::{Injection, Payload, PrepareExecError},
    probe::{PROBE_DIRFD, PROBE_FLAGS, PROBE_MODE, PROBE_REPLY},
};
use tokio::process::Child;

use crate::{Command, Tracker, error::SpawnError};

/// Returns whether the current process is already traced by an outer fspy
/// session (via `DYLD_INSERT_LIBRARIES`).
pub fn is_traced_by_outer_fspy() -> bool {
    // SAFETY: `c""` is a valid NUL-terminated C string; an active outer fspy
    // tracer intercepts the sentinel arguments and returns `PROBE_REPLY`, while
    // the kernel otherwise rejects the invalid descriptor/mode with `-1`.
    let ret = unsafe { libc::faccessat(PROBE_DIRFD, c"".as_ptr(), PROBE_MODE, PROBE_FLAGS) };
    ret == PROBE_REPLY
}

#[derive(Debug)]
pub struct SpyImpl {
    bash_path: PathBuf,
    darwin_utils_path: PathBuf,
    preload_path: PathBuf,
    spawn_file_actions_layout_verified: bool,
}

impl SpyImpl {
    /// Initialize the fs access spy with the paths of the preload library, the
    /// shell and the command line tools on disk.
    pub fn init() -> io::Result<Self> {
        const PRELOAD_CDYLIB: Artifact =
            artifact!("fspy_preload.dylib", "CARGO_CDYLIB_FILE_FSPY_PRELOAD_MACOS");

        let preload_path = PRELOAD_CDYLIB.path("fspy")?;
        let bash_path = macos_artifacts::OILS_BINARY.path("fspy")?;
        let darwin_utils_path = macos_artifacts::DARWIN_UTILS_BINARY.path("fspy")?;
        Ok(Self {
            preload_path,
            bash_path,
            darwin_utils_path,
            spawn_file_actions_layout_verified: verify_file_actions_layout(),
        })
    }

    pub(crate) fn spawn(
        &self,
        mut command: Command,
        tracker: Tracker,
        sender: AccessSender,
    ) -> Result<(Child, Tracker), SpawnError> {
        // Spawn-scoped storage for the injection, freed when this spawn
        // returns.
        let bump: bump_scope::Bump = bump_scope::Bump::new();
        let payload = Payload {
            channel: tracker.conf(),
            preload_path: self.preload_path.as_os_str().as_bytes(),
            bash_path: self.bash_path.as_os_str().as_bytes(),
            darwin_utils_path: self.darwin_utils_path.as_os_str().as_bytes(),
            spawn_file_actions_layout_verified: self.spawn_file_actions_layout_verified,
        };
        let injection = Injection::new(payload, &bump);

        // Record what resolving the program reads in the run's channel, as
        // the preload library does for the execs it intercepts.
        let mut exec = command.get_exec().map_err(SpawnError::OsSpawn)?;
        let dir = command.open_current_dir().map_err(SpawnError::OsSpawn)?;
        let cwd = dir.as_ref().map_or(CWD, OwnedFd::as_fd);
        injection
            .prepare_exec(
                &mut exec,
                // `Command::spawn` has already resolved the program against `PATH`.
                ExecResolveConfig::search_path_disabled().with_cwd(cwd),
                |path| sender.send(&PathAccess::Read(access::Path::from_bytes(path))),
            )
            .map_err(|error| match error {
                PrepareExecError::Exec(error) => {
                    SpawnError::OsSpawn(io::Error::from_raw_os_error(error.raw_os_error()))
                }
                PrepareExecError::NotInjectable => {
                    SpawnError::NotInjectable { program: OsStr::from_bytes(&exec.program).into() }
                }
            })?;
        drop(sender);
        command.set_exec(exec);
        command.env("FSPY", "1");

        let child = command.into_tokio_command().spawn().map_err(SpawnError::OsSpawn)?;
        Ok((child, tracker))
    }
}

#[cfg(test)]
mod tests {
    use std::{env, os::unix::process::ExitStatusExt as _, process};

    use super::*;

    /// The library doesn't link `std`, so its panic handler is fspy's own.
    #[test]
    fn preload_panic_prints_its_message_and_aborts() {
        let preload_path = SpyImpl::init().unwrap().preload_path;
        // Any program that accepts the library: it aborts before `main`.
        let output = process::Command::new(env::current_exe().unwrap())
            .arg("--list")
            .env("DYLD_INSERT_LIBRARIES", preload_path)
            .env("FSPY_PAYLOAD", "invalid")
            .output()
            .unwrap();
        let stderr = String::from_utf8(output.stderr).unwrap();
        assert_eq!(output.status.signal(), Some(libc::SIGABRT), "{stderr}");
        assert!(
            stderr.contains("Environment variable 'FSPY_PAYLOAD' is invalid"),
            "unexpected stderr: {stderr}"
        );
    }
}
