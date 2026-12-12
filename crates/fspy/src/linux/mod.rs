use std::{
    ffi::{CString, OsStr},
    fs::File,
    io::{self, Read as _},
    os::unix::ffi::OsStrExt as _,
    path::{Path, PathBuf},
};

use allocator_api2::SliceExt;
use fspy_exec::ExecResolveConfig;
use fspy_shared::ipc::PathAccess;
use fspy_shared_unix::{
    linux::{ExecName, LAUNCH_ENV_NAME, Launch, LaunchMode},
    probe::{PROBE_DIRFD, PROBE_FLAGS, PROBE_MODE, PROBE_REPLY},
};
use tokio::process::Child;
use vt_materialized_artifact::{Artifact, artifact};

use crate::{Command, Tracker, error::SpawnError};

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
    /// current user's own `vp_run` folder in the system temp dir.
    pub fn init() -> io::Result<Self> {
        let launcher_path = LAUNCHER.materialize().executable().at_user_temp_dir("vp_run")?;
        // Tracked processes exec the launcher by this path from any directory.
        Ok(Self { launcher_path: std::path::absolute(launcher_path.as_path())? })
    }

    pub(crate) fn spawn(&self, mut command: Command) -> Result<(Child, Tracker), SpawnError> {
        let tracker = Tracker::new().map_err(SpawnError::ChannelCreation)?;

        // Record what resolving the program reads in the run's channel, as
        // the launcher does for the execs it traps.
        let sender = tracker.sender().map_err(SpawnError::ChannelCreation)?;
        let mut exec = command.get_exec();
        // The kernel names the process after the path it execs, before
        // resolving `#!`.
        let exec_path = c_string(&exec.program)?;
        exec.resolve(
            |path| sender.send(&PathAccess::Read(Path::new(OsStr::from_bytes(path)).into())),
            // `Command::spawn` has already resolved the program against `PATH`.
            ExecResolveConfig::search_path_disabled(),
        )
        .map_err(|errno| {
            SpawnError::Injection(io::Error::from_raw_os_error(errno.raw_os_error()))
        })?;
        let program = Path::new(OsStr::from_bytes(&exec.program));
        sender.send(&PathAccess::Read(program.into()));
        drop(sender);

        // Fail like `execve` for a file the launcher cannot load.
        let mut header = Vec::with_capacity(64);
        File::open(program)
            .and_then(|file| file.take(64).read_to_end(&mut header))
            .map_err(SpawnError::OsSpawn)?;
        if !fspy_elf_loader::is_native_executable(&header) {
            return Err(SpawnError::OsSpawn(io::Error::from_raw_os_error(libc::ENOEXEC)));
        }

        let bump = bumpalo::Bump::new();
        let c_program = c_string(&exec.program)?;
        let launch = Launch {
            mode: LaunchMode::Root,
            channel: tracker.conf(),
            program: c_program.as_c_str().into(),
            exec_name: ExecName::Path(exec_path.as_c_str().into()),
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

        let child = command.into_tokio_command().spawn().map_err(SpawnError::OsSpawn)?;
        Ok((child, tracker))
    }
}
