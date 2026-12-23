use std::{alloc::Global, io};

use fspy_protocol::access::{
    AccessChannelConf, AccessCloseError, AccessReader, AccessReceiver, AccessSender, PathAccess,
    access_channel,
};

use crate::error::TrackingIncomplete;

/// Shared memory for one tracked run's file-access records, unless
/// [`Command::access_buffer_capacity`](crate::Command::access_buffer_capacity)
/// sets another size.
///
/// 4 GiB of sparse address space: none of it becomes real memory until
/// records land in it, and it leaves room for tens of millions of
/// accesses.
pub const DEFAULT_ACCESS_BUFFER_CAPACITY: usize = 4 * 1024 * 1024 * 1024;

/// Collects the file accesses of a tracked child and its descendants.
///
/// [`Command::spawn`](crate::Command::spawn) returns it next to the child.
/// Wait for the child to exit, then call [`Self::finish`]. Dropping it
/// without finishing discards what was collected.
pub struct Tracker {
    receiver: AccessReceiver<Global>,
}

impl Tracker {
    /// Creates the shared-memory channel of `capacity` bytes a tracked run
    /// reports into.
    pub(crate) fn new(capacity: usize) -> io::Result<Self> {
        Ok(Self { receiver: access_channel(capacity, Global)? })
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
    /// channel's gate (see [`fspy_protocol::channel::Receiver::close`]),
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
    use std::{alloc::Global, path::PathBuf};

    use fspy_protocol::access::{IpcStr, TrackingLoss, access_channel};

    use super::Tracker;
    use crate::error::TrackingIncomplete;

    #[test]
    fn finish_decodes_reported_loss() {
        let receiver = access_channel(1 << 30, Global).unwrap();
        let sender = receiver.sender().unwrap();

        let program = Box::<IpcStr>::from(if cfg!(windows) {
            r"C:\tools\esbuild.exe"
        } else {
            "/usr/bin/esbuild"
        });
        let program = &*program;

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

        let program = Box::<IpcStr>::from(if cfg!(windows) {
            r"C:\Windows\SysWOW64\cmd.exe"
        } else {
            "/windows/syswow64/cmd.exe"
        });
        let program = &*program;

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

    #[test]
    fn finish_decodes_hook_install_failure() {
        let program = Box::<IpcStr>::from("tool.exe");
        for (program, expected_program, expected_message) in [
            (
                Some(&*program),
                Some(PathBuf::from("tool.exe")),
                "could not install tracking hooks in `tool.exe`: ",
            ),
            (None, None, "could not install tracking hooks in `<unknown>`: "),
        ] {
            let receiver = access_channel(1 << 30, Global).unwrap();
            let sender = receiver.sender().unwrap();
            sender.report_loss(&TrackingLoss::HookInstallFailed { program, error: 8 });
            drop(sender);

            let Err(incomplete) = Tracker { receiver }.finish() else {
                panic!("expected TrackingIncomplete");
            };
            assert_eq!(
                incomplete,
                TrackingIncomplete::HookInstallFailed { program: expected_program, error: 8 }
            );
            assert!(incomplete.to_string().starts_with(expected_message), "{incomplete}");
        }
    }
}
