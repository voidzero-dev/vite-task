use std::io;

use allocator_api2::alloc::Global;
use fspy_shared::ipc::{
    AccessChannelConf, AccessCloseError, AccessReader, AccessReceiver, AccessSender, PathAccess,
    access_channel,
};

use crate::error::TrackingIncomplete;

/// Shared memory for one tracked run's file-access records.
///
/// 4 GiB of sparse address space: none of it becomes real memory until
/// records land in it, and it leaves room for tens of millions of
/// accesses.
const DEFAULT_SHM_CAPACITY: usize = 4 * 1024 * 1024 * 1024;

/// Overrides [`DEFAULT_SHM_CAPACITY`] with a byte count. Internal: it
/// exists so a test can shrink the region until a run overruns it, and
/// nothing outside this repository should set it.
const SHM_CAPACITY_ENV: &str = "VP_RUN_INTERNAL_FSPY_SHM_CAPACITY";

/// How much shared memory to give the next tracked run.
///
/// # Panics
///
/// When the override is set to something that is not a byte count. It is
/// ours to set, so a value we cannot read is a mistake worth stopping for
/// rather than quietly ignoring.
pub fn shm_capacity() -> usize {
    std::env::var_os(SHM_CAPACITY_ENV).map_or(DEFAULT_SHM_CAPACITY, |value| {
        value.to_str().and_then(|value| value.parse().ok()).unwrap_or_else(|| {
            panic!("{SHM_CAPACITY_ENV} is not a byte count: {}", value.display())
        })
    })
}

/// Collects the file accesses of a tracked child and its descendants.
///
/// [`Command::spawn`](crate::Command::spawn) returns it next to the child.
/// Wait for the child to exit, then call [`Self::finish`]. Dropping it
/// without finishing discards what was collected.
pub struct Tracker {
    receiver: AccessReceiver<Global>,
}

impl Tracker {
    /// Creates the shared-memory channel a tracked run reports into.
    pub(crate) fn new() -> io::Result<Self> {
        Ok(Self { receiver: access_channel(shm_capacity(), Global)? })
    }

    /// The configuration the tracked processes attach to the channel with.
    pub(crate) fn conf(&self) -> AccessChannelConf<'_> {
        self.receiver.conf()
    }

    /// A sender for recording accesses from this process, such as the reads
    /// made while resolving the program to spawn.
    pub(crate) fn sender(&self) -> io::Result<AccessSender> {
        self.receiver.sender()
    }

    /// Stops collecting and returns every access the run recorded.
    ///
    /// Call it once the child has exited: anything recorded after it, such
    /// as by descendants that outlive the child, is not collected. It never
    /// waits for tracked processes: closing reads one counter and shuts the
    /// channel's gate (see [`fspy_shared::ipc::channel::Receiver::close`]),
    /// so it runs inline however many records were reported.
    ///
    /// # Errors
    ///
    /// [`TrackingIncomplete`] when a tracked process could not record
    /// something it went on to do. What did arrive is then a subset of
    /// what the run really touched, so none of it is handed back.
    pub fn finish(self) -> Result<PathAccessIterable, TrackingIncomplete> {
        match self.receiver.close() {
            Ok(reader) => Ok(PathAccessIterable { reader }),
            Err(AccessCloseError::Capacity) => Err(TrackingIncomplete::ChannelCapacityExceeded),
            Err(AccessCloseError::Reported(report)) => {
                // Decode into an owned `TrackingIncomplete`; `report` drops
                // here, immediately releasing the shared-memory mapping.
                Err(report.decode().into())
            }
        }
    }
}

/// The path accesses a tracked run recorded, returned by
/// [`Tracker::finish`].
pub struct PathAccessIterable {
    reader: AccessReader,
}

impl PathAccessIterable {
    /// Iterates over the path accesses in the order they were made.
    ///
    /// Accesses made at the same time by different threads or processes
    /// appear in an unspecified order relative to each other.
    pub fn iter(&self) -> impl Iterator<Item = PathAccess<'_>> {
        self.reader.iter()
    }
}

#[cfg(test)]
mod tests {
    use std::path::PathBuf;

    use allocator_api2::alloc::Global;
    use fspy_shared::ipc::{IpcStr, TrackingLoss, access_channel};

    use super::Tracker;
    use crate::error::TrackingIncomplete;

    #[test]
    fn finish_decodes_reported_loss() {
        let receiver = access_channel(1 << 30, Global).unwrap();
        let sender = receiver.sender().unwrap();

        #[cfg(unix)]
        let raw = b"/usr/bin/esbuild";
        #[cfg(unix)]
        let program = IpcStr::from_bytes(raw);
        #[cfg(windows)]
        let raw: Vec<u16> = r"C:\tools\esbuild.exe".encode_utf16().collect();
        #[cfg(windows)]
        let program = IpcStr::from_wide(&raw);

        sender.report_loss(&TrackingLoss::SeccompInstallFailed { program, errno: 1 });
        drop(sender);

        let Err(incomplete) = Tracker { receiver }.finish() else {
            panic!("expected TrackingIncomplete");
        };
        let expected_path = PathBuf::from(program.to_cow_os_str().into_owned());
        assert_eq!(
            incomplete,
            TrackingIncomplete::SeccompInstallFailed { program: expected_path, errno: 1 }
        );
        assert!(incomplete.to_string().contains("could not install seccomp filter"));
    }

    #[test]
    fn finish_decodes_unsupported_process_architecture() {
        let receiver = access_channel(1 << 30, Global).unwrap();
        let sender = receiver.sender().unwrap();

        #[cfg(unix)]
        let raw = b"/windows/syswow64/cmd.exe";
        #[cfg(unix)]
        let program = IpcStr::from_bytes(raw);
        #[cfg(windows)]
        let raw: Vec<u16> = r"C:\Windows\SysWOW64\cmd.exe".encode_utf16().collect();
        #[cfg(windows)]
        let program = IpcStr::from_wide(&raw);

        sender.report_loss(&TrackingLoss::UnsupportedProcessArchitecture {
            program: Some(program),
            machine: 0x014c,
        });
        drop(sender);

        let Err(incomplete) = Tracker { receiver }.finish() else {
            panic!("expected TrackingIncomplete");
        };
        let expected_path = PathBuf::from(program.to_cow_os_str().into_owned());
        assert_eq!(
            incomplete,
            TrackingIncomplete::UnsupportedProcessArchitecture {
                program: Some(expected_path),
                machine: 0x014c,
            }
        );
        assert!(incomplete.to_string().contains("cannot track 32-bit x86 process"));

        let receiver_no_path = access_channel(1 << 30, Global).unwrap();
        let sender_no_path = receiver_no_path.sender().unwrap();
        sender_no_path.report_loss(&TrackingLoss::UnsupportedProcessArchitecture {
            program: None,
            machine: 0x014c,
        });
        drop(sender_no_path);
        let Err(incomplete_no_path) = Tracker { receiver: receiver_no_path }.finish() else {
            panic!("expected TrackingIncomplete");
        };
        assert_eq!(incomplete_no_path.to_string(), "cannot track 32-bit x86 process");
    }
}
