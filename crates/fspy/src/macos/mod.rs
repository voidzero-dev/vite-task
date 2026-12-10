mod macos_artifacts;

use std::io;

use fspy_exec::ExecResolveConfig;
use fspy_shared::ipc::{IpcStr, PathAccess, access_channel};
use fspy_shared_unix::{
    payload::{Payload, encode_payload},
    probe::{PROBE_DIRFD, PROBE_FLAGS, PROBE_MODE, PROBE_REPLY},
    spawn::handle_exec,
};
use futures_util::FutureExt;
use tokio::task::spawn_blocking;
use tokio_util::sync::CancellationToken;

use crate::{
    ChildTermination, Command, TrackedChild, arena::PathAccessArena, error::SpawnError,
    ipc::ChannelAccesses,
};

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
    /// the current user's own `vp_run` folder in the system temp dir.
    pub fn init() -> io::Result<Self> {
        let preload_path = {
            use vt_materialized_artifact::{Artifact, artifact};

            const PRELOAD_CDYLIB: Artifact =
                artifact!("fspy_preload", "CARGO_CDYLIB_FILE_FSPY_PRELOAD_MACOS");

            let preload_cdylib_path =
                PRELOAD_CDYLIB.materialize().suffix(".dylib").at_user_temp_dir("vp_run")?;
            preload_cdylib_path.as_path().into()
        };

        Ok(Self {
            preload_path,
            bash_path: macos_artifacts::OILS_BINARY
                .materialize()
                .executable()
                .at_user_temp_dir("vp_run")?
                .as_path()
                .into(),
            coreutils_path: macos_artifacts::COREUTILS_BINARY
                .materialize()
                .executable()
                .at_user_temp_dir("vp_run")?
                .as_path()
                .into(),
        })
    }

    pub(crate) async fn spawn(
        &self,
        mut command: Command,
        cancellation_token: CancellationToken,
    ) -> Result<TrackedChild, SpawnError> {
        let ipc_receiver =
            access_channel(crate::ipc::shm_capacity(), allocator_api2::alloc::Global)
                .map_err(SpawnError::ChannelCreation)?;

        let payload = Payload {
            ipc_channel_conf: ipc_receiver.conf(),
            preload_path: &self.preload_path,
            artifacts: fspy_shared_unix::payload::Artifacts {
                bash_path: &self.bash_path,
                coreutils_path: &self.coreutils_path,
            },
        };

        // Spawn-scoped storage for the encoded payload, freed when this
        // spawn returns.
        let payload_bump = bumpalo::Bump::new();
        let encoded_payload = encode_payload(payload, &payload_bump);

        let mut exec = command.get_exec();
        let mut exec_resolve_accesses = PathAccessArena::default();
        let pre_exec = handle_exec(
            &mut exec,
            // `Command::spawn` has already resolved the program against `PATH`.
            ExecResolveConfig::search_path_disabled(),
            &encoded_payload,
            |path| {
                exec_resolve_accesses.add(PathAccess::Read(path.into()));
            },
        )
        .map_err(|err| SpawnError::Injection(err.into()))?;
        command.set_exec(exec);
        command.env("FSPY", "1");

        let mut tokio_command = command.into_tokio_command();

        // SAFETY: the pre_exec closure only calls pre_exec.run() which is safe to call in a fork context
        unsafe {
            tokio_command.pre_exec(move || {
                if let Some(pre_exec) = pre_exec.as_ref() {
                    pre_exec.run()?;
                }
                Ok(())
            });
        }

        // tokio_command.spawn blocks while executing the `pre_exec` closure.
        // Run it inside spawn_blocking to avoid blocking the tokio runtime.
        let mut child = spawn_blocking(move || tokio_command.spawn())
            .await
            .map_err(|err| SpawnError::OsSpawn(err.into()))?
            .map_err(SpawnError::OsSpawn)?;

        Ok(TrackedChild {
            stdin: child.stdin.take(),
            stdout: child.stdout.take(),
            stderr: child.stderr.take(),
            // Keep polling for the child to exit in the background even if `wait_handle` is not awaited,
            // because we need to close the channel as soon as the child exits.
            wait_handle: tokio::spawn(async move {
                let status = tokio::select! {
                    status = child.wait() => status?,
                    () = cancellation_token.cancelled() => {
                        child.start_kill()?;
                        child.wait().await?
                    }
                };

                // Close the ipc channel after the child has exited.
                // We are not interested in path accesses from descendants after the main child has exited.
                let path_accesses = ChannelAccesses::try_from(ipc_receiver)
                    .map(|ipc_accesses| PathAccessIterable { exec_resolve_accesses, ipc_accesses });

                io::Result::Ok(ChildTermination { status, path_accesses })
            })
            .map(|f| f?) // flatten JoinError and io::Result
            .boxed(),
        })
    }
}

pub struct PathAccessIterable {
    exec_resolve_accesses: PathAccessArena,
    ipc_accesses: ChannelAccesses,
}

impl PathAccessIterable {
    /// Iterates over the path accesses in the order they were made.
    ///
    /// Accesses made at the same time by different threads or processes
    /// appear in an unspecified order relative to each other.
    pub fn iter(&self) -> impl Iterator<Item = PathAccess<'_>> {
        // Resolving the program happens before the child is spawned.
        let accesses_in_arena = self.exec_resolve_accesses.borrow_accesses().iter().copied();
        let accesses_in_shm = self.ipc_accesses.iter_path_accesses();
        accesses_in_arena.chain(accesses_in_shm)
    }
}
