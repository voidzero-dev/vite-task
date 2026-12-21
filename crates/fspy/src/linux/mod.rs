use std::{
    ffi::{CString, OsStr},
    fs::{File, OpenOptions},
    io,
    os::{
        fd::AsRawFd as _,
        unix::{ffi::OsStrExt as _, fs::OpenOptionsExt as _},
    },
    path::{Path, PathBuf},
};

use fspy_artifact::{Artifact, artifact};
use fspy_exec::ExecResolveConfig;
use fspy_shared::ipc::{self, AccessSender, PathAccess};
use fspy_shared_unix::{
    linux::{ExecName, LAUNCH_ENV_NAME, Launch, LaunchMode},
    probe::{PROBE_DIRFD, PROBE_FLAGS, PROBE_MODE, PROBE_REPLY},
};
use tokio::process::Child;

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
    /// current user's own `fspy` folder in the system temp dir.
    pub fn init() -> io::Result<Self> {
        let launcher_path = LAUNCHER.materialize().executable().at_user_temp_dir("fspy")?;
        // Tracked processes exec the launcher by this path from any directory.
        Ok(Self { launcher_path: std::path::absolute(launcher_path.as_path())? })
    }

    pub(crate) fn spawn(
        &self,
        mut command: Command,
        tracker: Tracker,
        sender: AccessSender,
    ) -> Result<(Child, Tracker), SpawnError> {
        // Record what resolving the program reads in the run's channel, as
        // the launcher does for the execs it traps.
        let mut exec = command.get_exec();
        // `Command::spawn` resolved the program in this process's working
        // directory. Make it absolute so the command's working directory,
        // when relative, doesn't apply to it a second time.
        let program = std::path::absolute(Path::new(OsStr::from_bytes(&exec.program)))
            .map_err(SpawnError::OsSpawn)?;
        exec.program = program.as_os_str().as_bytes().to_vec();
        // The kernel names the process after the path it execs, before
        // resolving `#!`.
        let exec_path = c_string(&exec.program)?;
        // Other relative paths, such as a `#!` interpreter, resolve in the
        // directory the program runs in. `chdir` needs only search
        // permission there, and an `O_PATH` open never blocks on a FIFO.
        let cwd = command
            .get_current_dir()
            .map(|dir| {
                OpenOptions::new()
                    .read(true)
                    .custom_flags(libc::O_PATH | libc::O_DIRECTORY)
                    .open(dir)
            })
            .transpose()
            .map_err(SpawnError::OsSpawn)?;
        // Paths are reported absolute, joined onto the directory as `getcwd`
        // names it, symlinks and `..` resolved, as the launcher reports them.
        let report_dir = command
            .get_current_dir()
            .map_or_else(std::env::current_dir, std::fs::canonicalize)
            .map_err(SpawnError::OsSpawn)?;
        // SAFETY: `cwd` stays open until resolution returns, and `AT_FDCWD` is
        // a reserved value the resolution's calls accept.
        let cwd_fd = unsafe {
            fspy_nostd::BorrowedFd::borrow_raw(cwd.as_ref().map_or(libc::AT_FDCWD, File::as_raw_fd))
        };
        // Fails as `execve` would, since the kernel only execs the launcher:
        // the launcher could no longer report an error to this spawn.
        let program_file = exec
            .resolve(
                |path| {
                    let path = report_dir.join(Path::new(OsStr::from_bytes(path)));
                    sender.send(&PathAccess::Read(ipc::Path::from_bytes(
                        path.as_os_str().as_bytes(),
                    )));
                },
                // `Command::spawn` has already resolved the program against `PATH`.
                ExecResolveConfig::search_path_disabled().with_cwd(cwd_fd),
            )
            .map_err(|errno| {
                SpawnError::OsSpawn(io::Error::from_raw_os_error(errno.raw_os_error()))
            })?;
        drop(cwd);
        drop(sender);

        let bump: bump_scope::Bump = bump_scope::Bump::new();
        let c_program = c_string(&exec.program)?;
        let program_fd = program_file.as_raw_fd();
        let launch = Launch {
            mode: LaunchMode::Root,
            channel: tracker.conf(),
            program: c_program.as_c_str().into(),
            program_fd: u32::try_from(program_fd).expect("a negative descriptor"),
            exec_name: ExecName::Path(exec_path.as_c_str().into()),
        }
        .encode_in(&bump);
        exec.envs.push((LAUNCH_ENV_NAME.to_vec(), Some(launch.to_vec())));
        exec.program = self.launcher_path.as_os_str().as_bytes().to_vec();
        command.set_exec(exec);
        command.env("FSPY", "1");

        let mut child_command = command.into_tokio_command();
        // The launcher loads the program from the file `resolve` checked.
        // Only the child may inherit it: in this process, a spawn on another
        // thread would inherit it too.
        // SAFETY: `fcntl` is async-signal-safe, so the child may call it
        // between `fork` and `exec`.
        unsafe {
            child_command.pre_exec(move || {
                if libc::fcntl(program_fd, libc::F_SETFD, 0) == -1 {
                    Err(io::Error::last_os_error())
                } else {
                    Ok(())
                }
            })
        };
        let child = child_command.spawn().map_err(SpawnError::OsSpawn)?;
        drop(program_file);
        Ok((child, tracker))
    }
}
