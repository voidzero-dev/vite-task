use std::{
    ffi::{CString, OsStr},
    fs::File,
    io::{self, Read as _},
    os::unix::ffi::OsStrExt as _,
    path::{Path, PathBuf},
};

use allocator_api2::SliceExt;
use fspy_exec::ExecResolveConfig;
use fspy_shared::ipc::{PathAccess, access_channel};
use fspy_shared_unix::{
    linux::{LAUNCH_ENV_NAME, Launch, LaunchMode},
    probe::{PROBE_DIRFD, PROBE_FLAGS, PROBE_MODE, PROBE_REPLY},
};
use futures_util::FutureExt as _;
use tokio_util::sync::CancellationToken;
use vt_materialized_artifact::{Artifact, artifact};

use crate::{
    ChildTermination, Command, TrackedChild, arena::PathAccessArena, error::SpawnError,
    ipc::ChannelAccesses,
};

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
    /// current user's own `vp_run` folder in the system temp dir.
    pub fn init() -> io::Result<Self> {
        let launcher_path = LAUNCHER.materialize().executable().at_user_temp_dir("vp_run")?;
        // Tracked processes exec the launcher by this path from any directory.
        Ok(Self { launcher_path: std::path::absolute(launcher_path.as_path())? })
    }

    #[expect(
        clippy::unused_async,
        clippy::unused_async_trait_impl,
        reason = "matches the other platforms' `spawn`, which await"
    )]
    pub(crate) async fn spawn(
        &self,
        mut command: Command,
        cancellation_token: CancellationToken,
    ) -> Result<TrackedChild, SpawnError> {
        let ipc_receiver =
            access_channel(crate::ipc::shm_capacity(), allocator_api2::alloc::Global)
                .map_err(SpawnError::ChannelCreation)?;

        let mut exec = command.get_exec();
        let mut exec_resolve_accesses = PathAccessArena::default();
        exec.resolve(
            |path| {
                exec_resolve_accesses
                    .add(PathAccess::Read(Path::new(OsStr::from_bytes(path)).into()));
            },
            // `Command::spawn` has already resolved the program against `PATH`.
            ExecResolveConfig::search_path_disabled(),
        )
        .map_err(|errno| {
            SpawnError::Injection(io::Error::from_raw_os_error(errno.raw_os_error()))
        })?;
        let program = Path::new(OsStr::from_bytes(&exec.program));
        exec_resolve_accesses.add(PathAccess::Read(program.into()));

        // Fail like `execve` for a file the launcher cannot load.
        let mut header = Vec::with_capacity(64);
        File::open(program)
            .and_then(|file| file.take(64).read_to_end(&mut header))
            .map_err(SpawnError::OsSpawn)?;
        if !fspy_elf_loader::is_native_executable(&header) {
            return Err(SpawnError::OsSpawn(io::Error::from_raw_os_error(libc::ENOEXEC)));
        }

        let bump = bumpalo::Bump::new();
        // `exec.resolve` has already failed a program with a NUL inside, as
        // `execve` would.
        let c_program = CString::new(exec.program.as_slice())
            .map_err(|_| SpawnError::OsSpawn(io::Error::from_raw_os_error(libc::EINVAL)))?;
        let launch = Launch {
            mode: LaunchMode::Root,
            channel: ipc_receiver.conf(),
            program: c_program.as_c_str().into(),
        }
        .encode_in(&bump);
        exec.envs.push((
            SliceExt::to_vec_in(LAUNCH_ENV_NAME, allocator_api2::alloc::Global),
            Some(SliceExt::to_vec_in(launch, allocator_api2::alloc::Global)),
        ));
        exec.program = SliceExt::to_vec_in(
            self.launcher_path.as_os_str().as_bytes(),
            allocator_api2::alloc::Global,
        );
        command.set_exec(exec);
        command.env("FSPY", "1");

        let mut child = command.into_tokio_command().spawn().map_err(SpawnError::OsSpawn)?;

        Ok(TrackedChild {
            stdin: child.stdin.take(),
            stdout: child.stdout.take(),
            stderr: child.stderr.take(),
            // Keep polling for the child to exit in the background even if
            // `wait_handle` is not awaited, so the channel closes as soon as
            // the child exits.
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
