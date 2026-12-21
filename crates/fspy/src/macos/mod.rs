mod macos_artifacts;

use std::{io, os::unix::ffi::OsStrExt as _};

use fspy_exec::ExecResolveConfig;
use fspy_shared::ipc::{self, IpcStr, PathAccess};
use fspy_shared_unix::{
    payload::{Payload, encode_payload},
    probe::{PROBE_DIRFD, PROBE_FLAGS, PROBE_MODE, PROBE_REPLY},
    spawn::handle_exec,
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
#[expect(clippy::struct_field_names, reason = "each field names a distinct injected path")]
pub struct SpyImpl {
    bash_path: Box<IpcStr>,
    coreutils_path: Box<IpcStr>,
    preload_path: Box<IpcStr>,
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
        })
    }

    pub(crate) fn spawn(&self, mut command: Command) -> Result<(Child, Tracker), SpawnError> {
        let tracker = Tracker::new(command.get_access_buffer_capacity())
            .map_err(SpawnError::ChannelCreation)?;

        let payload = Payload {
            ipc_channel_conf: tracker.conf(),
            preload_path: &self.preload_path,
            artifacts: fspy_shared_unix::payload::Artifacts {
                bash_path: &self.bash_path,
                coreutils_path: &self.coreutils_path,
            },
        };

        // Spawn-scoped storage for the encoded payload, freed when this
        // spawn returns.
        let payload_bump: bump_scope::Bump = bump_scope::Bump::new();
        let encoded_payload = encode_payload(payload, &payload_bump);

        // Record what resolving the program reads in the run's channel, as
        // the preload library does for the execs it intercepts.
        let sender = tracker.sender().map_err(SpawnError::ChannelCreation)?;
        let mut exec = command.get_exec();
        handle_exec(
            &mut exec,
            // `Command::spawn` has already resolved the program against `PATH`.
            ExecResolveConfig::search_path_disabled(),
            &encoded_payload,
            |path| {
                sender.send(&PathAccess::Read(ipc::Path::from_bytes(path.as_os_str().as_bytes())));
            },
        )
        .map_err(|err| SpawnError::Injection(err.into()))?;
        drop(sender);
        command.set_exec(exec);
        command.env("FSPY", "1");

        let child = command.into_tokio_command().spawn().map_err(SpawnError::OsSpawn)?;
        Ok((child, tracker))
    }
}
