#[cfg(unix)]
use std::{alloc::Global, io};
use std::{
    ffi::{OsStr, OsString},
    path::{Path, PathBuf},
    process::Stdio,
};

#[cfg(unix)]
use fspy_exec::Exec;
use fspy_protocol::access::AccessSender;
use tokio::process::{Child, Command as TokioCommand};

use crate::{
    SPY_IMPL, Tracker, error::SpawnError, ipc::DEFAULT_ACCESS_BUFFER_CAPACITY,
    resolve::ProgramSearch,
};

/// Whether two environment variable names name the same variable: ASCII
/// letters ignore case on Windows, and names compare exactly elsewhere.
///
/// Windows ignores the case of non-ASCII letters too, but this compares them
/// exactly.
pub fn env_name_eq(a: &OsStr, b: &OsStr) -> bool {
    if cfg!(windows) { a.eq_ignore_ascii_case(b) } else { a == b }
}

/// A program to run with file access tracking, configured like
/// [`std::process::Command`].
#[derive(Debug)]
pub struct Command {
    program: OsString,
    args: Vec<OsString>,
    envs: Vec<(OsString, OsString)>,
    cwd: Option<PathBuf>,
    #[cfg(unix)]
    arg0: Option<OsString>,

    stderr: Option<Stdio>,
    stdout: Option<Stdio>,
    stdin: Option<Stdio>,

    access_buffer_capacity: usize,
}

impl Command {
    /// Create a new command to spy on the given program.
    /// Initially, environment variables are not inherited from the parent.
    /// To inherit, explicitly use `.envs(std::env::vars_os())`.
    pub fn new<P: AsRef<OsStr>>(program: P) -> Self {
        Self {
            program: program.as_ref().to_os_string(),
            args: Vec::new(),
            envs: Vec::new(),
            cwd: None,
            #[cfg(unix)]
            arg0: None,
            stderr: None,
            stdout: None,
            stdin: None,
            access_buffer_capacity: DEFAULT_ACCESS_BUFFER_CAPACITY,
        }
    }

    /// Opens the directory the program runs in, to resolve relative paths such
    /// as a `#!` interpreter there. Returns `None` for this process's.
    #[cfg(unix)]
    pub(crate) fn open_current_dir(&self) -> io::Result<Option<fspy_os::OwnedFd>> {
        use std::{
            fs::OpenOptions,
            os::{fd::IntoRawFd as _, unix::fs::OpenOptionsExt as _},
        };

        // `chdir` needs only search permission on the directory, and so do
        // these opens. Neither blocks on a FIFO.
        #[cfg(target_os = "linux")]
        const OPEN_DIR: libc::c_int = libc::O_PATH | libc::O_DIRECTORY;
        #[cfg(target_os = "macos")]
        const OPEN_DIR: libc::c_int = libc::O_SEARCH;

        let Some(dir) = &self.cwd else {
            return Ok(None);
        };
        let dir = OpenOptions::new().read(true).custom_flags(OPEN_DIR).open(dir)?;
        // SAFETY: `into_raw_fd` gives up the ownership this takes.
        Ok(Some(unsafe { fspy_os::OwnedFd::from_raw_fd(dir.into_raw_fd()) }))
    }

    /// The exec of the program, which `resolve_program` must have found.
    #[cfg(unix)]
    pub(crate) fn get_exec(&self) -> io::Result<Exec<Global>> {
        use std::{iter::once, os::unix::ffi::OsStrExt};

        let arg0 = self.arg0.as_ref().unwrap_or(&self.program);
        // The program was found from this process's working directory. Make it
        // absolute so the command's working directory, when relative, doesn't
        // apply to it a second time.
        let program = std::path::absolute(&self.program)?;
        Ok(Exec {
            program: program.as_os_str().as_bytes().to_vec(),
            args: once(arg0).chain(&self.args).map(|arg| arg.as_bytes().to_vec()).collect(),
            envs: self
                .envs
                .iter()
                .map(|(name, value)| (name.as_bytes().to_vec(), Some(value.as_bytes().to_vec())))
                .collect(),
        })
    }

    #[cfg(unix)]
    pub(crate) fn set_exec(&mut self, mut exec: Exec<Global>) {
        use std::os::unix::ffi::OsStrExt;

        let to_os_string = |bytes: &[u8]| OsStr::from_bytes(bytes).to_os_string();
        self.program = to_os_string(&exec.program);
        self.arg0 = Some(to_os_string(&exec.args.remove(0)));
        self.args = exec.args.iter().map(|arg| to_os_string(arg)).collect();
        self.envs = exec
            .envs
            .iter()
            .map(|(name, value)| {
                (to_os_string(name), to_os_string(value.as_deref().unwrap_or_default()))
            })
            .collect();
    }

    pub fn env_remove<K: AsRef<OsStr>>(&mut self, key: K) -> &mut Self {
        self.envs.retain(|(name, _)| !env_name_eq(name, key.as_ref()));
        self
    }

    pub fn stderr<T: Into<Stdio>>(&mut self, cfg: T) -> &mut Self {
        self.stderr = Some(cfg.into());
        self
    }

    pub fn stdout<T: Into<Stdio>>(&mut self, cfg: T) -> &mut Self {
        self.stdout = Some(cfg.into());
        self
    }

    pub fn stdin<T: Into<Stdio>>(&mut self, cfg: T) -> &mut Self {
        self.stdin = Some(cfg.into());
        self
    }

    pub fn env<K, V>(&mut self, key: K, val: V) -> &mut Self
    where
        K: AsRef<OsStr>,
        V: AsRef<OsStr>,
    {
        let (key, val) = (key.as_ref(), val.as_ref());
        // Like a map insert: an existing name keeps its spelling.
        if let Some((_, value)) = self.envs.iter_mut().find(|(name, _)| env_name_eq(name, key)) {
            val.clone_into(value);
        } else {
            self.envs.push((key.to_os_string(), val.to_os_string()));
        }
        self
    }

    pub fn envs<I, K, V>(&mut self, vars: I) -> &mut Self
    where
        I: IntoIterator<Item = (K, V)>,
        K: AsRef<OsStr>,
        V: AsRef<OsStr>,
    {
        for (key, val) in vars {
            self.env(key, val);
        }
        self
    }

    pub fn current_dir<P: AsRef<Path>>(&mut self, dir: P) -> &mut Self {
        self.cwd = Some(dir.as_ref().to_owned());
        self
    }

    pub fn arg<S: AsRef<OsStr>>(&mut self, arg: S) -> &mut Self {
        self.args.push(arg.as_ref().to_os_string());
        self
    }

    pub fn args<I, S>(&mut self, args: I) -> &mut Self
    where
        I: IntoIterator<Item = S>,
        S: AsRef<OsStr>,
    {
        self.args.extend(args.into_iter().map(|arg| arg.as_ref().to_os_string()));
        self
    }

    /// Sets the size, in bytes, of the buffer the program and its descendants
    /// record their file accesses in. The default is 4 GiB, enough for tens
    /// of millions of accesses.
    ///
    /// The buffer is reserved address space, and only the part that records
    /// land in becomes memory. When a run records more than fits, the program
    /// keeps running, and [`Tracker::finish`] returns
    /// [`TrackingIncomplete::ChannelCapacityExceeded`](crate::TrackingIncomplete::ChannelCapacityExceeded)
    /// instead of the accesses.
    ///
    /// [`Self::spawn`] fails with [`SpawnError::ChannelCreation`] when the
    /// buffer has no room for the table that indexes the records, which
    /// takes 512 MiB of it.
    pub const fn access_buffer_capacity(&mut self, bytes: usize) -> &mut Self {
        self.access_buffer_capacity = bytes;
        self
    }

    /// Spawns the program with file access tracking.
    ///
    /// Returns the child and the [`Tracker`] collecting the file accesses of
    /// the child and its descendants. Wait for the child with
    /// [`Child::wait`], and kill it with [`Child::start_kill`] to cancel the
    /// run, then call [`Tracker::finish`] for the accesses.
    ///
    /// # Errors
    ///
    /// Returns [`SpawnError::AlreadyTraced`] if the current process is already
    /// tracked by an outer fspy session, [`SpawnError::Init`] if the tracking
    /// machinery cannot be initialized, or another [`SpawnError`] if program
    /// resolution fails or the process cannot be spawned.
    ///
    /// # Panics
    ///
    /// Panics if no `cwd` is set and `std::env::current_dir()` fails.
    pub fn spawn(mut self) -> Result<(Child, Tracker), SpawnError> {
        if crate::os_impl::is_traced_by_outer_fspy() {
            return Err(SpawnError::AlreadyTraced);
        }
        let tracker =
            Tracker::new(self.access_buffer_capacity).map_err(SpawnError::ChannelCreation)?;
        // One sender for this process's records: each maps the whole
        // channel again.
        let sender = tracker.sender().map_err(SpawnError::ChannelCreation)?;
        self.resolve_program(&sender)?;
        match &*SPY_IMPL {
            Ok(spy) => spy.spawn(self, tracker, sender),
            Err(error) => {
                Err(SpawnError::Init(std::io::Error::new(error.kind(), error.to_string())))
            }
        }
    }

    /// Resolves the program name to a full path using the command's `PATH`
    /// and working directory, recording through `sender` every path the
    /// search looks at.
    fn resolve_program(&mut self, sender: &AccessSender) -> Result<(), SpawnError> {
        let cwd = self
            .cwd
            .clone()
            .unwrap_or_else(|| std::env::current_dir().expect("failed to get current dir"));
        let search = ProgramSearch { envs: &self.envs, cwd: &cwd, sender };
        let program = which::WhichConfig::new_with_sys(&search)
            .binary_name(self.program.clone())
            .first_result();
        self.program = program
            .map_err(|_| SpawnError::ProgramNotFound {
                program: self.program.clone(),
                path: which::sys::Sys::env_path(&search),
                cwd: search.cwd.to_owned(),
            })?
            .into_os_string();
        Ok(())
    }

    /// Convert to a `tokio::process::Command` without tracking.
    #[must_use]
    pub(crate) fn into_tokio_command(self) -> TokioCommand {
        let mut tokio_cmd = TokioCommand::new(self.program);
        if let Some(cwd) = &self.cwd {
            tokio_cmd.current_dir(cwd);
        }

        #[cfg(unix)]
        if let Some(arg0) = self.arg0 {
            tokio_cmd.arg0(arg0);
        }
        tokio_cmd.args(self.args);
        tokio_cmd.env_clear();
        tokio_cmd.envs(self.envs);

        if let Some(stdin) = self.stdin {
            tokio_cmd.stdin(stdin);
        }

        if let Some(stdout) = self.stdout {
            tokio_cmd.stdout(stdout);
        }

        if let Some(stderr) = self.stderr {
            tokio_cmd.stderr(stderr);
        }

        tokio_cmd
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn env_names_follow_platform_rules() {
        let mut command = Command::new("program");
        command.env("Path", "first").env("PATH", "second");

        let mut envs: Vec<_> =
            command.envs.iter().map(|(name, value)| (&**name, &**value)).collect();
        envs.sort_unstable();
        if cfg!(windows) {
            assert_eq!(envs, [(OsStr::new("Path"), OsStr::new("second"))]);
        } else {
            assert_eq!(
                envs,
                [
                    (OsStr::new("PATH"), OsStr::new("second")),
                    (OsStr::new("Path"), OsStr::new("first"))
                ]
            );
        }

        command.env_remove("path");
        assert_eq!(command.envs.len(), if cfg!(windows) { 0 } else { 2 });
    }
}
