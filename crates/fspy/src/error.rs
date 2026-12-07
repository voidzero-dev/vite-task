use std::{ffi::OsString, path::PathBuf};

#[derive(thiserror::Error, Debug)]
pub enum SpawnError {
    #[error(
        "could not resolve the full path of program '{}' with PATH={} under cwd({})",
        .program.display(),
        .path.as_deref().unwrap_or_else(|| std::ffi::OsStr::new("<not set>")).display(),
        .cwd.display()
    )]
    Which {
        program: OsString,
        path: Option<OsString>,
        cwd: PathBuf,
        #[source]
        cause: which::Error,
    },

    #[error("failed to create IPC channel: {0}")]
    ChannelCreation(std::io::Error),

    /// On unix systems, the injection happens before the spawn actually occurs on.
    /// On Windows, the injection happens after the spawn but before resuming the process.
    #[error("failed to prepare the command for injection: {0}")]
    Injection(std::io::Error),

    #[error("underlying os error: {0}")]
    OsSpawn(std::io::Error),
}

/// Why complete file accesses could not be collected for a tracked child
/// process.
///
/// The run itself is unaffected: recording must never stop the program doing
/// the work. What cannot be done is anything that needs every access, caching
/// above all, which has to treat the run as untracked rather than as having
/// touched only a subset of paths.
#[derive(thiserror::Error, Clone, PartialEq, Eq, Debug)]
pub enum UntrackedReason {
    /// A tracked process could not record a file access it went on to perform,
    /// so the accesses collected for the run are a subset of what it really
    /// touched.
    #[error(transparent)]
    Incomplete(#[from] TrackingIncomplete),

    /// The current process is already running inside an outer `fspy` tracker,
    /// so this child was spawned untracked and its accesses are captured by
    /// the outer tracker instead.
    #[error("automatic file tracking is already active in a parent process")]
    Nested,
}

/// Why a tracked process could not record every file access it went on to
/// perform.
#[derive(thiserror::Error, Clone, PartialEq, Eq, Debug)]
pub enum TrackingIncomplete {
    /// The shared-memory tracking channel ran out of capacity (buffer space,
    /// descriptor slots, or the single-record length limit).
    #[error("the tracking channel ran out of capacity")]
    ChannelCapacityExceeded,

    /// Installing the Linux seccomp filter failed before executing a binary,
    /// so it ran untracked.
    #[error(
        "could not install seccomp filter for `{}`: {}",
        .program.display(),
        std::io::Error::from_raw_os_error(*.errno)
    )]
    SeccompInstallFailed { program: PathBuf, errno: i32 },

    /// The Linux file-access tracker binary could not be written to the temp
    /// directory, so the command ran untracked.
    #[error("could not prepare the Linux file-access tracker")]
    TrackerUnavailable,
}

impl From<fspy_shared::ipc::TrackingLoss<'_>> for TrackingIncomplete {
    fn from(loss: fspy_shared::ipc::TrackingLoss<'_>) -> Self {
        match loss {
            fspy_shared::ipc::TrackingLoss::SeccompInstallFailed { program, errno } => {
                Self::SeccompInstallFailed {
                    program: PathBuf::from(program.to_cow_os_str().into_owned()),
                    errno,
                }
            }
        }
    }
}
