//! What a traced process reports: the accesses it made, and why some may be
//! missing.

mod path;

#[cfg(feature = "std")]
use core::alloc::Allocator;

pub use fspy_ipc_str::IpcStr;
pub use path::Path;
use wincode::{SchemaRead, SchemaWrite};

use crate::channel;

/// Structured reason a traced process could not record everything it went on
/// to do.
///
/// Sent through [`AccessSender::report_loss`] before performing the untracked
/// operation and decoded by the receiver when closing the channel.
#[derive(SchemaWrite, SchemaRead, Debug, Clone, Copy, PartialEq, Eq)]
#[wincode(tag_encoding = "u8")]
pub enum TrackingLoss<'a> {
    /// Installing the Linux seccomp filter failed before executing a binary,
    /// so the process proceeded untracked.
    SeccompInstallFailed {
        /// Executable path after exec resolution (may be a script's `#!`
        /// interpreter, or remain relative when `PATH` search is disabled).
        program: &'a IpcStr,
        /// Raw OS `errno` returned by filter installation (e.g. `EPERM`).
        errno: i32,
    },
    /// A spawned Windows child process has a different processor architecture
    /// than the tracker (for example, a 32-bit x86 child launched from a
    /// 64-bit process), so the preload DLL could not be injected and the
    /// process proceeded untracked.
    UnsupportedProcessArchitecture {
        /// Full executable image path of the untracked process, if it could be
        /// queried from the process handle.
        program: Option<&'a IpcStr>,
        /// PE machine type (`IMAGE_FILE_MACHINE_*`) of the child process
        /// (for example `0x014c` for 32-bit x86).
        machine: u16,
    },
    /// The preload DLL could not install its hooks in a Windows process, so
    /// the process proceeded untracked.
    HookInstallFailed {
        /// Full executable image path of the untracked process, if it could be
        /// queried.
        program: Option<&'a IpcStr>,
        /// Win32 error code of the step that failed.
        error: u32,
    },
    /// The path of the Windows preload DLL needs an alias, because it isn't
    /// ASCII or is too long, and the process can't get one. So the DLL could
    /// not be injected and the process proceeded untracked.
    PreloadAliasFailed {
        /// Path of the preload DLL.
        dll_path: &'a IpcStr,
        /// Win32 error code of the step that failed.
        error: u32,
    },
}

/// Channel protocol for fspy file-access tracing.
pub struct AccessProtocol;

impl channel::ChannelProtocol for AccessProtocol {
    type Loss<'a> = TrackingLoss<'a>;
    type Record<'a> = PathAccess<'a>;
}

/// Serializable configuration for creating [`AccessSender`]s.
pub type AccessChannelConf<'a> = channel::ChannelConf<'a, AccessProtocol>;

/// Sender for [`PathAccess`] records and [`TrackingLoss`] reports.
pub type AccessSender = channel::Sender<AccessProtocol>;

/// Receiver for [`PathAccess`] records.
#[cfg(feature = "std")]
pub type AccessReceiver<A> = channel::Receiver<AccessProtocol, A>;

/// Reader iterating over committed [`PathAccess`] records.
#[cfg(feature = "std")]
pub type AccessReader = channel::RecordReader<AccessProtocol>;

/// Error returned when closing an [`AccessReceiver`] fails.
#[cfg(feature = "std")]
pub type AccessCloseError = channel::CloseError<AccessProtocol>;

/// Creates an IPC channel carrying [`PathAccess`] records.
#[cfg(feature = "std")]
pub fn access_channel<A: Allocator>(
    capacity: usize,
    allocator: A,
) -> std::io::Result<AccessReceiver<A>> {
    channel::channel(capacity, allocator)
}

/// The kind of a single-path access, for building a record before its path
/// is resolved.
///
/// The clients choose it from an intercepted call's arguments, resolve the
/// path, then build the record with [`AccessMode::with_path`]. It is never
/// sent: [`PathAccess`] is the record, and accesses that touch more than one
/// path build it directly.
#[derive(Debug, PartialEq, Eq, Clone, Copy)]
pub enum AccessMode {
    Read,
    Write,
    ReadWrite,
    /// `changed` is [`PathAccess::ReadDir`]'s.
    ReadDir {
        changed: Option<i64>,
    },
    Mkdir,
}

impl AccessMode {
    #[must_use]
    pub const fn with_path(self, path: &Path) -> PathAccess<'_> {
        match self {
            Self::Read => PathAccess::Read(path),
            Self::Write => PathAccess::Write(path),
            Self::ReadWrite => PathAccess::ReadWrite(path),
            Self::ReadDir { changed } => PathAccess::ReadDir { path, changed },
            Self::Mkdir => PathAccess::Mkdir(path),
        }
    }
}

/// What a traced process did: a file system access, with the paths it touched,
/// or an exec that fspy blocked.
// TODO: add follow_symlinks (O_NOFOLLOW)
#[derive(SchemaWrite, SchemaRead, Debug, Clone, Copy, PartialEq, Eq, Hash)]
#[wincode(tag_encoding = "u8")]
pub enum PathAccess<'a> {
    Read(&'a Path),
    Write(&'a Path),
    ReadWrite(&'a Path),
    /// A folder whose entries were read.
    ReadDir {
        path: &'a Path,
        /// When the folder last changed, looked up right before its entries were
        /// read, or `None` if that failed. It tells which version of the folder
        /// the process saw: adding, removing and renaming an entry each change
        /// it, and programs can't set it. In nanoseconds since the Unix epoch
        /// (`st_ctim`) on macOS and Linux, and on Windows, NTFS's change time,
        /// in units of 100 nanoseconds since 1601.
        changed: Option<i64>,
    },
    /// A file or a whole folder moved from `source` to `target` in one call,
    /// without being opened, recorded whether or not the call succeeded.
    Move {
        /// Empty if its absolute path can't be read.
        source: &'a Path,
        target: &'a Path,
    },
    /// A file or a whole folder copied from `source` to `target` in one call,
    /// without either being opened, recorded whether or not the call
    /// succeeded. The files and folders under a copied folder get no records
    /// of their own.
    Copy {
        /// Empty if its absolute path can't be read.
        source: &'a Path,
        target: &'a Path,
    },
    /// A folder made by `mkdir`, recorded whether or not the call succeeded,
    /// so the folder may have been there already.
    Mkdir(&'a Path),
    /// An exec of this program that fspy made fail, because the program would
    /// have run untracked. Only on macOS. `#!` scripts are resolved, so it's
    /// their interpreter. The files read to resolve it have their own records.
    BlockedExec(&'a Path),
}

impl<'a> PathAccess<'a> {
    /// The paths this access touched: the source and the target of a move or
    /// a copy, and the one path of any other access. A blocked exec touched
    /// none.
    pub fn paths(self) -> impl Iterator<Item = &'a Path> {
        let paths = match self {
            PathAccess::Read(path)
            | PathAccess::Write(path)
            | PathAccess::ReadWrite(path)
            | PathAccess::ReadDir { path, changed: _ }
            | PathAccess::Mkdir(path) => [Some(path), None],
            PathAccess::Move { source, target } | PathAccess::Copy { source, target } => {
                [Some(source), Some(target)]
            }
            PathAccess::BlockedExec(_) => [None, None],
        };
        paths.into_iter().flatten()
    }
}
