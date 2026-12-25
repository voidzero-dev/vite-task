//! Finds the program a [`Command`](crate::Command) names, and records in
//! the run's channel every path the search touches.

use std::{
    ffi::{OsStr, OsString},
    fs::{DirEntry, Metadata},
    io,
    path::{Path, PathBuf},
};

use fspy_protocol::access::{self, AccessSender, PathAccess};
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

            self.sender
                .send(&PathAccess::Read(access::Path::from_bytes(path.as_os_str().as_bytes())));
        }
        #[cfg(windows)]
        if let Ok(path) = omnipath::windows::WinPathExt::to_verbatim(path) {
            use std::{alloc::Global, os::windows::ffi::OsStrExt as _};

            let wide = path.as_os_str().encode_wide().collect::<Vec<u16>>();
            let path = fspy_protocol::access::IpcStr::from_wide_in(&wide, Global)
                .expect("the global allocator does not fail");
            self.sender.send(&PathAccess::Read(access::Path::from_ipc_str(&path)));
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
