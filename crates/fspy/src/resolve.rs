//! Finds the program a [`Command`](crate::Command) names, and records in
//! the run's channel every path the search touches. On Unix, also resolves
//! the `#!` lines the program starts with.

use std::{
    ffi::{OsStr, OsString},
    fs::{DirEntry, Metadata},
    io,
    path::{Path, PathBuf},
};

use fspy_shared::ipc::{self, AccessSender, PathAccess};
use which::sys::{RealSys, Sys};

/// The variable `which` expands a leading `~` in a `PATH` entry from.
#[cfg(unix)]
const HOME_ENV_NAME: &str = "HOME";
#[cfg(windows)]
const HOME_ENV_NAME: &str = "USERPROFILE";

/// The system `which` searches: the command's environment and working
/// directory, and the file system, where every path looked at is recorded
/// before it is looked at, found or not.
pub struct ProgramSearch<'a> {
    pub envs: &'a [(OsString, OsString)],
    pub cwd: &'a Path,
    pub sender: &'a AccessSender,
}

impl ProgramSearch<'_> {
    fn env(&self, name: &str) -> Option<&OsStr> {
        self.envs
            .iter()
            .find(|(env_name, _)| crate::command::env_name_eq(env_name, OsStr::new(name)))
            .map(|(_, value)| value.as_os_str())
    }

    /// Records a read of `path`, in the absolute form the tracked processes
    /// report paths in.
    fn record_read(&self, path: &Path) {
        // Only an empty path has no absolute form, and looking it up fails
        // without touching the file system.
        #[cfg(unix)]
        if let Ok(path) = std::path::absolute(path) {
            use std::os::unix::ffi::OsStrExt as _;

            self.sender.send(&PathAccess::Read(ipc::Path::from_bytes(path.as_os_str().as_bytes())));
        }
        #[cfg(windows)]
        if let Ok(path) = omnipath::windows::WinPathExt::to_verbatim(path) {
            use std::{alloc::Global, os::windows::ffi::OsStrExt as _};

            let wide = path.as_os_str().encode_wide().collect::<Vec<u16>>();
            let path = fspy_shared::ipc::IpcStr::from_wide_in(&wide, Global)
                .expect("the global allocator does not fail");
            self.sender.send(&PathAccess::Read(ipc::Path::from_ipc_str(&path)));
        }
    }
}

impl Sys for ProgramSearch<'_> {
    type Metadata = Metadata;
    type ReadDirEntry = DirEntry;

    fn is_windows(&self) -> bool {
        cfg!(windows)
    }

    fn current_dir(&self) -> io::Result<PathBuf> {
        Ok(self.cwd.to_owned())
    }

    /// The home folder variable, unless it is empty, which
    /// `std::env::home_dir` treats as unset too. `which` would otherwise
    /// expand `~/bin` in `PATH` to `bin` in the working directory.
    fn home_dir(&self) -> Option<PathBuf> {
        self.env(HOME_ENV_NAME).filter(|home| !home.is_empty()).map(PathBuf::from)
    }

    fn env_split_paths(&self, paths: &OsStr) -> Vec<PathBuf> {
        std::env::split_paths(paths).collect()
    }

    fn env_path(&self) -> Option<OsString> {
        self.env("PATH").map(OsStr::to_owned)
    }

    fn env_path_ext(&self) -> Option<OsString> {
        if cfg!(windows) { self.env("PATHEXT").map(OsStr::to_owned) } else { None }
    }

    fn metadata(&self, path: &Path) -> io::Result<Metadata> {
        self.record_read(path);
        std::fs::metadata(path)
    }

    fn symlink_metadata(&self, path: &Path) -> io::Result<Metadata> {
        self.record_read(path);
        std::fs::symlink_metadata(path)
    }

    /// Fails without listing anything. `which` lists the found program's
    /// folder only on Windows, to give the program's name the casing it has
    /// on disk, and keeps the name as it is when the listing fails. That
    /// keeps the name as the `PATH` entry and the command spell it, as
    /// `std::process::Command` does, and the folder's listing out of the
    /// run's inputs.
    fn read_dir(&self, _path: &Path) -> io::Result<Box<dyn Iterator<Item = io::Result<DirEntry>>>> {
        Err(io::ErrorKind::Unsupported.into())
    }

    fn is_valid_executable(&self, path: &Path) -> io::Result<bool> {
        self.record_read(path);
        RealSys.is_valid_executable(path)
    }
}

/// Resolves what the exec of `command` runs, as the kernel does in the
/// directory the program runs in, and records through `sender` what that
/// reads, as a tracked process does for its own execs.
///
/// `Command::spawn` must have resolved the program against `PATH`. Returns the
/// program's absolute path, and the exec of the file that runs: the program,
/// or the interpreter its `#!` line names.
///
/// Fails as the exec itself would.
#[cfg(unix)]
pub fn resolve_exec(
    command: &crate::Command,
    sender: &AccessSender,
) -> Result<(PathBuf, fspy_exec::Exec<std::alloc::Global>), crate::error::SpawnError> {
    use std::{
        fs::{File, OpenOptions},
        os::{
            fd::AsRawFd as _,
            unix::{ffi::OsStrExt as _, fs::OpenOptionsExt as _},
        },
    };

    use fspy_exec::ExecResolveConfig;

    use crate::error::SpawnError;

    // `chdir` needs only search permission on the directory, and so do these
    // opens. Neither blocks on a FIFO.
    #[cfg(target_os = "linux")]
    const OPEN_DIR: libc::c_int = libc::O_PATH | libc::O_DIRECTORY;
    #[cfg(target_os = "macos")]
    const OPEN_DIR: libc::c_int = libc::O_SEARCH;

    let mut exec = command.get_exec();
    // `Command::spawn` resolved the program in this process's working
    // directory. Make it absolute so the command's working directory, when
    // relative, doesn't apply to it a second time.
    let program = std::path::absolute(Path::new(OsStr::from_bytes(&exec.program)))
        .map_err(SpawnError::OsSpawn)?;
    exec.program = program.as_os_str().as_bytes().to_vec();
    // Other relative paths, such as a `#!` interpreter, resolve in the
    // directory the program runs in.
    let cwd = command
        .get_current_dir()
        .map(|dir| OpenOptions::new().read(true).custom_flags(OPEN_DIR).open(dir))
        .transpose()
        .map_err(SpawnError::OsSpawn)?;
    // Paths are reported absolute, joined onto the directory as `getcwd`
    // names it, symlinks and `..` resolved, as tracked processes report them.
    let report_dir = command
        .get_current_dir()
        .map_or_else(std::env::current_dir, std::fs::canonicalize)
        .map_err(SpawnError::OsSpawn)?;
    // SAFETY: `cwd` stays open until resolution returns, and `AT_FDCWD` is a
    // reserved value the resolution's calls accept.
    let cwd_fd = unsafe {
        fspy_nostd::BorrowedFd::borrow_raw(cwd.as_ref().map_or(libc::AT_FDCWD, File::as_raw_fd))
    };
    // On Linux, the kernel only execs the launcher, which could no longer
    // report an error to this spawn. The launcher opens the program by path
    // again rather than inheriting this file: clearing its close-on-exec flag
    // in the child only would take a `pre_exec`, which makes std `fork`
    // instead of `posix_spawn`.
    exec.resolve(
        |path| {
            let path = report_dir.join(Path::new(OsStr::from_bytes(path)));
            sender.send(&PathAccess::Read(ipc::Path::from_bytes(path.as_os_str().as_bytes())));
        },
        ExecResolveConfig::search_path_disabled().with_cwd(cwd_fd),
    )
    .map_err(|errno| SpawnError::OsSpawn(io::Error::from_raw_os_error(errno.raw_os_error())))?;
    // `inject` looks at the folder the file that runs is in, and would take a
    // relative `#!` interpreter to be in this process's working directory.
    #[cfg(target_os = "macos")]
    {
        // `inject` compares the folder as text. `absolute` drops the `.` that
        // would make `/./bin` differ from `/bin`.
        let absolute = std::path::absolute(report_dir.join(OsStr::from_bytes(&exec.program)))
            .map_err(SpawnError::OsSpawn)?;
        exec.program = absolute.as_os_str().as_bytes().to_vec();
    }
    Ok((program, exec))
}
