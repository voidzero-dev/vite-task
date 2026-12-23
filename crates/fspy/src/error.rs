use std::{ffi::OsString, fmt, path::PathBuf};

#[derive(thiserror::Error, Debug)]
pub enum SpawnError {
    /// No executable named by the command's program was found: on its
    /// `PATH`, or in its working directory when the name has a path
    /// separator.
    #[error(
        "could not find program '{}' with PATH={} in cwd {}",
        .program.display(),
        .path.as_deref().unwrap_or_else(|| std::ffi::OsStr::new("<not set>")).display(),
        .cwd.display()
    )]
    ProgramNotFound { program: OsString, path: Option<OsString>, cwd: PathBuf },

    #[error("failed to create IPC channel: {0}")]
    ChannelCreation(std::io::Error),

    /// The program was started but could not be prepared for tracking, so it
    /// was killed before it ran. Only on Windows, where fspy injects into the
    /// started process.
    #[error("failed to prepare the command for injection: {0}")]
    Injection(std::io::Error),

    /// The current process is already tracked by an outer fspy session, so a
    /// second tracer cannot be started inside it.
    #[error("already tracked by an outer fspy session")]
    AlreadyTraced,

    #[error("underlying os error: {0}")]
    OsSpawn(std::io::Error),
}

/// Human-readable name for a Windows PE `IMAGE_FILE_MACHINE_*` constant.
const fn process_architecture_name(machine: u16) -> Option<&'static str> {
    match machine {
        0x014c => Some("32-bit x86"),
        0x01c4 => Some("32-bit ARM"),
        0x8664 => Some("x64"),
        0xaa64 => Some("ARM64"),
        _ => None,
    }
}

/// A tracked process could not record a file access it went on to perform,
/// so the accesses collected for the run are a subset of what it really
/// touched.
///
/// The run itself is unaffected: recording must never stop the program
/// doing the work. What cannot be done is anything that needs every
/// access, caching above all, which has to treat the run as untracked
/// rather than as having touched only the paths that fit.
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

    /// A spawned Windows process had a different processor architecture than
    /// the tracker (for example, a 32-bit x86 child launched from a 64-bit
    /// process), so it ran untracked.
    #[error("{}", UnsupportedArchDisplay(.program.as_deref(), *.machine))]
    UnsupportedProcessArchitecture { program: Option<PathBuf>, machine: u16 },

    /// The hooks that record file accesses could not be installed in a
    /// Windows process, so it ran untracked.
    #[error(
        "could not install tracking hooks in `{}`: {}",
        .program.as_deref().unwrap_or_else(|| std::path::Path::new("<unknown>")).display(),
        std::io::Error::from_raw_os_error(*.error)
    )]
    HookInstallFailed { program: Option<PathBuf>, error: i32 },
}

struct UnsupportedArchDisplay<'a>(Option<&'a std::path::Path>, u16);

impl fmt::Display for UnsupportedArchDisplay<'_> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match (process_architecture_name(self.1), self.0) {
            (Some(arch), Some(path)) => {
                write!(f, "cannot track {arch} process `{}`", path.display())
            }
            (Some(arch), None) => write!(f, "cannot track {arch} process"),
            (None, Some(path)) => {
                write!(
                    f,
                    "cannot track process `{}` (unsupported architecture 0x{:04x})",
                    path.display(),
                    self.1
                )
            }
            (None, None) => {
                write!(f, "cannot track process (unsupported architecture 0x{:04x})", self.1)
            }
        }
    }
}

impl From<fspy_protocol::access::TrackingLoss<'_>> for TrackingIncomplete {
    fn from(loss: fspy_protocol::access::TrackingLoss<'_>) -> Self {
        match loss {
            fspy_protocol::access::TrackingLoss::SeccompInstallFailed { program, errno } => {
                Self::SeccompInstallFailed {
                    program: PathBuf::from(program.to_cow_os_str().into_owned()),
                    errno,
                }
            }
            fspy_protocol::access::TrackingLoss::UnsupportedProcessArchitecture {
                program,
                machine,
            } => Self::UnsupportedProcessArchitecture {
                program: program.map(|p| PathBuf::from(p.to_cow_os_str().into_owned())),
                machine,
            },
            fspy_protocol::access::TrackingLoss::HookInstallFailed { program, error } => {
                Self::HookInstallFailed {
                    program: program.map(|p| PathBuf::from(p.to_cow_os_str().into_owned())),
                    error: error.cast_signed(),
                }
            }
        }
    }
}
