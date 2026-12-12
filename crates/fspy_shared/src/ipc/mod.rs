pub mod channel;
mod ipc_path;
use core::iter;

#[cfg(not(target_os = "none"))]
use allocator_api2::alloc::Allocator;
#[cfg(not(target_os = "none"))]
use bumpalo::Bump;
pub use ipc_path::IpcPath;
pub use vt_ipc_str::IpcStr;
use wincode::{SchemaRead, SchemaWrite};

/// Structured reason a traced process could not record everything it went on
/// to do.
///
/// Sent through [`AccessSender::report_loss`] before performing the untracked
/// operation and decoded by the receiver when closing the channel.
#[derive(SchemaWrite, SchemaRead, Debug, Clone, Copy, PartialEq, Eq)]
#[wincode(tag_encoding = "u8")]
pub enum TrackingLoss<'a> {
    /// Installing the Linux seccomp-unotify filter failed before executing a
    /// binary, so the process proceeded untracked.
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
#[cfg(not(target_os = "none"))]
pub type AccessReceiver<A> = channel::Receiver<AccessProtocol, A>;

/// Reader iterating over committed [`PathAccess`] records.
#[cfg(not(target_os = "none"))]
pub type AccessReader = channel::RecordReader<AccessProtocol>;

/// Error returned when closing an [`AccessReceiver`] fails.
#[cfg(not(target_os = "none"))]
pub type AccessCloseError = channel::CloseError<AccessProtocol>;

/// Creates an IPC channel carrying [`PathAccess`] records.
#[expect(clippy::missing_errors_doc, reason = "non-vt crate: cannot use vt_str/vt_path types")]
#[cfg(not(target_os = "none"))]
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
    ReadDir,
    RenameTarget,
    Mkdir,
}

impl AccessMode {
    #[must_use]
    pub const fn with_path(self, path: &IpcPath) -> PathAccess<'_> {
        match self {
            Self::Read => PathAccess::Read(path),
            Self::Write => PathAccess::Write(path),
            Self::ReadWrite => PathAccess::ReadWrite(path),
            Self::ReadDir => PathAccess::ReadDir(path),
            Self::RenameTarget => PathAccess::RenameTarget(path),
            Self::Mkdir => PathAccess::Mkdir(path),
        }
    }
}

/// A file system access made by a traced process, with the paths it touched.
// TODO: add follow_symlinks (O_NOFOLLOW)
#[derive(SchemaWrite, SchemaRead, Debug, Clone, Copy, PartialEq, Eq)]
#[wincode(tag_encoding = "u8")]
pub enum PathAccess<'a> {
    Read(&'a IpcPath),
    Write(&'a IpcPath),
    ReadWrite(&'a IpcPath),
    ReadDir(&'a IpcPath),
    /// The new path of a rename, or of a clone of a folder on macOS. What is
    /// there after the call, a file or a whole folder, was put there without
    /// being opened.
    RenameTarget(&'a IpcPath),
    /// A folder made by `mkdir`, recorded whether or not the call succeeded,
    /// so the folder may have been there already.
    Mkdir(&'a IpcPath),
}

impl<'a> PathAccess<'a> {
    /// The paths this access touched.
    pub fn paths(self) -> impl Iterator<Item = &'a IpcPath> {
        match self {
            PathAccess::Read(path)
            | PathAccess::Write(path)
            | PathAccess::ReadWrite(path)
            | PathAccess::ReadDir(path)
            | PathAccess::RenameTarget(path)
            | PathAccess::Mkdir(path) => iter::once(path),
        }
    }

    #[cfg(not(target_os = "none"))]
    #[must_use]
    pub fn clone_in<'bump>(&self, bump: &'bump Bump) -> PathAccess<'bump> {
        match self {
            PathAccess::Read(path) => PathAccess::Read(path.clone_in(bump)),
            PathAccess::Write(path) => PathAccess::Write(path.clone_in(bump)),
            PathAccess::ReadWrite(path) => PathAccess::ReadWrite(path.clone_in(bump)),
            PathAccess::ReadDir(path) => PathAccess::ReadDir(path.clone_in(bump)),
            PathAccess::RenameTarget(path) => PathAccess::RenameTarget(path.clone_in(bump)),
            PathAccess::Mkdir(path) => PathAccess::Mkdir(path.clone_in(bump)),
        }
    }
}
