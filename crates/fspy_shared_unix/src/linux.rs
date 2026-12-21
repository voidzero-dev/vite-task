//! How fspy tells `fspy_preload_linux`, the launcher that runs each tracked
//! Linux program, what to run.
//!
//! The launcher's own `argv` is the program's, so `/proc/<pid>/cmdline` reads
//! as it would untracked. The [`LAUNCH_ENV_NAME`] environment variable holds
//! a [`Launch`], which the launcher removes from the program's environment,
//! and the launcher inherits the program's file open.

use core::alloc::Allocator;

use fspy_nostd::{CStr, Thin};
use fspy_shared::ipc::AccessChannelConf;
use wincode::{SchemaRead, SchemaWrite};

pub use crate::codec::DecodeError;

/// The environment variable that tells the launcher what to run.
pub const LAUNCH_ENV_NAME: &[u8] = b"FSPY_LAUNCH";

/// What a launcher runs. [`LAUNCH_ENV_NAME`] holds its wincode serialization
/// in base64 (standard alphabet, no padding).
#[derive(SchemaWrite, SchemaRead)]
pub struct Launch<'a> {
    pub mode: LaunchMode,
    /// The access channel the launcher reports to.
    pub channel: AccessChannelConf<'a>,
    /// The path of the ELF file to load, with `#!` already resolved, which
    /// the launcher only reports and execs untracked when it cannot track.
    pub program: CStr<'a, Thin>,
    /// The ELF file to load, open for reading without close-on-exec. It is
    /// the file fspy checked the exec against, which `program` may no longer
    /// name. The launcher loads the program from it and closes it.
    pub program_fd: u32,
    /// What the exec named, from which the launcher names the process as
    /// the kernel's exec would have.
    pub exec_name: ExecName<'a>,
}

/// What an exec named, which the kernel takes the process's name (`comm`)
/// and `AT_EXECFN` from.
#[derive(SchemaWrite, SchemaRead, Clone, Copy)]
pub enum ExecName<'a> {
    /// A path, as the kernel's exec takes it: the path given, or
    /// `/dev/fd/<dirfd>/<path>` for a relative `execveat`. It is
    /// `AT_EXECFN`, and its last component is `comm`.
    Path(CStr<'a, Thin>),
    /// `execveat(fd, "", AT_EMPTY_PATH)`. `AT_EXECFN` is `/dev/fd/<fd>`, and
    /// `comm` is the name of the program's file.
    EmptyPath { fd: u32 },
}

/// Who started a launcher.
#[derive(SchemaWrite, SchemaRead, Clone, Copy, Debug, PartialEq, Eq)]
pub enum LaunchMode {
    /// fspy spawned the launcher. It installs the seccomp filter and keeps
    /// the signal mask it inherited.
    Root,
    /// A tracked process exec'd the launcher, which inherits the filter.
    Nested {
        /// The signal mask to run the program with. A nested launcher starts
        /// with the mask of the `SIGSYS` handler that exec'd it.
        sigmask: u64,
        /// Whether the process that exec'd the launcher installed a seccomp
        /// filter of its own, which the launcher inherits too.
        target_filter: bool,
    },
}

impl<'a> Launch<'a> {
    /// Encodes the value of [`LAUNCH_ENV_NAME`], leaking it into `allocator`.
    #[must_use]
    pub fn encode_in<'b, A: Allocator + Clone + 'b>(&self, allocator: A) -> &'b [u8] {
        crate::codec::encode(self, allocator)
    }

    /// Decodes a `NAME=VALUE` environment entry, or returns `None` if it is
    /// not [`LAUNCH_ENV_NAME`]. The result borrows bytes leaked into
    /// `allocator`.
    #[must_use]
    pub fn from_env_entry<A: Allocator + 'a>(
        entry: &[u8],
        allocator: A,
    ) -> Option<Result<Self, DecodeError>> {
        let value = entry.strip_prefix(LAUNCH_ENV_NAME)?.strip_prefix(b"=")?;
        Some(crate::codec::decode(value, allocator))
    }
}

#[cfg(test)]
mod tests {
    use alloc::alloc::Global;

    use fspy_nostd::{CStr, Thin};
    use fspy_shared::ipc::{AccessChannelConf, IpcStr};

    use super::{ExecName, Launch, LaunchMode};

    fn entry(value: &[u8]) -> Vec<u8> {
        [&b"FSPY_LAUNCH="[..], value].concat()
    }

    #[test]
    fn launch_round_trips() {
        let shm_id = wincode::serialize(&IpcStr::from_bytes(b"/dev/shm/fspy")).unwrap();
        let channel: AccessChannelConf<'_> = wincode::deserialize(&shm_id).unwrap();
        for mode in [
            LaunchMode::Root,
            LaunchMode::Nested { sigmask: 0, target_filter: false },
            LaunchMode::Nested { sigmask: u64::MAX, target_filter: true },
        ] {
            for (program, program_fd, exec_name) in [
                (c"/a:b/c", 3, ExecName::Path(CStr::<Thin>::from(c"./a:b/c"))),
                (c"rel/\xff", u32::MAX, ExecName::EmptyPath { fd: 3 }),
            ] {
                let launch = Launch {
                    mode,
                    channel,
                    program: CStr::<Thin>::from(program),
                    program_fd,
                    exec_name,
                };
                let decoded = Launch::from_env_entry(&entry(launch.encode_in(Global)), Global)
                    .unwrap()
                    .unwrap();
                assert_eq!(decoded.mode, mode);
                assert_eq!(
                    wincode::serialize(&decoded.channel).unwrap(),
                    wincode::serialize(&channel).unwrap()
                );
                assert_eq!(
                    decoded.program.count().as_units_with_nul(),
                    program.to_bytes_with_nul()
                );
                assert_eq!(decoded.program_fd, program_fd);
                match (decoded.exec_name, exec_name) {
                    (ExecName::Path(decoded), ExecName::Path(path)) => assert_eq!(
                        decoded.count().as_units_with_nul(),
                        path.count().as_units_with_nul()
                    ),
                    (ExecName::EmptyPath { fd: decoded }, ExecName::EmptyPath { fd }) => {
                        assert_eq!(decoded, fd);
                    }
                    _ => panic!("the exec name changed kind"),
                }
            }
        }
    }

    #[test]
    fn other_entries_and_invalid_values_are_told_apart() {
        assert!(Launch::from_env_entry(b"FSPY_LAUNCHED=AA", Global).is_none());
        assert!(Launch::from_env_entry(b"FSPY_LAUNCH", Global).is_none());
        assert!(Launch::from_env_entry(&entry(b"not base64!"), Global).unwrap().is_err());
        // A mode tag past the last variant.
        assert!(Launch::from_env_entry(&entry(b"AgAAAA"), Global).unwrap().is_err());
    }
}
