mod file_actions;
mod macos_artifacts;

use std::io;

use file_actions::verify_file_actions_layout;
use fspy_exec::ExecResolveConfig;
use fspy_nostd::{CWD, OwnedFd};
use fspy_shared::ipc::{self, AccessSender, IpcStr, PathAccess};
use fspy_shared_unix::{
    payload::{Payload, encode_payload},
    probe::{PROBE_DIRFD, PROBE_FLAGS, PROBE_MODE, PROBE_REPLY},
    spawn::inject,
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
    bash_path: Box<IpcStr>,
    coreutils_path: Box<IpcStr>,
    preload_path: Box<IpcStr>,
    spawn_file_actions_layout_verified: bool,
}

impl SpyImpl {
    /// Initialize the fs access spy by writing the preload library on disk, in
    /// the current user's own `fspy` folder in the system temp dir.
    pub fn init() -> io::Result<Self> {
        let preload_path = {
            use fspy_artifact::{Artifact, artifact};

            const PRELOAD_CDYLIB: Artifact =
                artifact!("fspy_preload", "CARGO_CDYLIB_FILE_FSPY_PRELOAD_MACOS");

            let preload_cdylib_path =
                PRELOAD_CDYLIB.materialize().suffix(".dylib").at_user_temp_dir("fspy")?;
            preload_cdylib_path.as_path().into()
        };

        Ok(Self {
            preload_path,
            bash_path: macos_artifacts::OILS_BINARY
                .materialize()
                .executable()
                .at_user_temp_dir("fspy")?
                .as_path()
                .into(),
            coreutils_path: macos_artifacts::COREUTILS_BINARY
                .materialize()
                .executable()
                .at_user_temp_dir("fspy")?
                .as_path()
                .into(),
            spawn_file_actions_layout_verified: verify_file_actions_layout(),
        })
    }

    pub(crate) fn spawn(
        &self,
        mut command: Command,
        tracker: Tracker,
        sender: AccessSender,
    ) -> Result<(Child, Tracker), SpawnError> {
        let payload = Payload {
            ipc_channel_conf: tracker.conf(),
            preload_path: &self.preload_path,
            artifacts: fspy_shared_unix::payload::Artifacts {
                bash_path: &self.bash_path,
                coreutils_path: &self.coreutils_path,
            },
            spawn_file_actions_layout_verified: self.spawn_file_actions_layout_verified,
        };

        // Spawn-scoped storage for the encoded payload, freed when this
        // spawn returns.
        let payload_bump: bump_scope::Bump = bump_scope::Bump::new();
        let encoded_payload = encode_payload(payload, &payload_bump);

        // Record what resolving the program reads in the run's channel, as
        // the preload library does for the execs it intercepts.
        let mut exec = command.get_exec().map_err(SpawnError::OsSpawn)?;
        let dir = command.open_current_dir().map_err(SpawnError::OsSpawn)?;
        let cwd = dir.as_ref().map_or(CWD, OwnedFd::as_fd);
        let program_fd = exec
            .resolve(
                |path| sender.send(&PathAccess::Read(ipc::Path::from_bytes(path))),
                // `Command::spawn` has already resolved the program against `PATH`.
                ExecResolveConfig::search_path_disabled().with_cwd(cwd),
            )
            .map_err(|error| {
                SpawnError::OsSpawn(io::Error::from_raw_os_error(error.raw_os_error()))
            })?;
        inject(&mut exec, cwd, program_fd.as_fd(), &encoded_payload)
            .map_err(|err| SpawnError::Injection(err.into()))?;
        drop(program_fd);
        drop(sender);
        command.set_exec(exec);
        command.env("FSPY", "1");

        let child = command.into_tokio_command().spawn().map_err(SpawnError::OsSpawn)?;
        Ok((child, tracker))
    }
}
