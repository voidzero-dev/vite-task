//! How fspy tells `fspy_preload_linux`, the launcher that runs each tracked
//! Linux program, what to run.
//!
//! The launcher's own `argv` is the program's, so `/proc/<pid>/cmdline` reads
//! as it would untracked. The [`LAUNCH_ENV_NAME`] environment variable holds
//! `MODE:SIGMASK:BOOTSTRAP:PROGRAM`, which the launcher removes from the
//! program's environment.
//!
//! `MODE` says whether the launcher installs the seccomp filter
//! ([`MODE_ROOT`]) or inherits it from the tracked process that exec'd it
//! ([`MODE_NESTED`], or [`MODE_NESTED_TARGET_FILTER`] when that process
//! installed a seccomp filter of its own). `SIGMASK`, empty or 16 hex digits,
//! is the signal mask to run the program with: a nested launcher starts with
//! the mask of the `SIGSYS` handler that exec'd it. `BOOTSTRAP` names the
//! access channel, and `PROGRAM` is the ELF file to load, with `#!` already
//! resolved.

use allocator_api2::{alloc::Allocator, vec::Vec};
use fspy_shared::ipc::AccessChannelConf;

pub use crate::codec::DecodeError;

/// The environment variable that tells the launcher what to run.
pub const LAUNCH_ENV_NAME: &[u8] = b"FSPY_LAUNCH";
/// The mode of a launcher that fspy spawns.
pub const MODE_ROOT: &[u8] = b"root";
/// The mode of a launcher that a tracked process execs.
pub const MODE_NESTED: &[u8] = b"nested";
/// The mode of a launcher that a tracked process with a seccomp filter of
/// its own execs.
pub const MODE_NESTED_TARGET_FILTER: &[u8] = b"nested-filtered";

const HEX: &[u8; 16] = b"0123456789abcdef";

/// What a launcher runs, decoded from [`LAUNCH_ENV_NAME`].
pub struct Launch<'a> {
    pub mode: &'a [u8],
    /// `None` keeps the inherited signal mask.
    pub sigmask: Option<u64>,
    pub bootstrap: &'a [u8],
    /// The rest of the environment entry, so it ends where the entry does.
    pub program: &'a [u8],
}

impl<'a> Launch<'a> {
    /// Encodes the value of [`LAUNCH_ENV_NAME`].
    pub fn encode_in<A: Allocator>(&self, allocator: A) -> Vec<u8, A> {
        let mut value = Vec::with_capacity_in(
            self.mode.len() + 16 + self.bootstrap.len() + self.program.len() + 3,
            allocator,
        );
        value.extend_from_slice(self.mode);
        value.push(b':');
        if let Some(sigmask) = self.sigmask {
            for byte in sigmask.to_be_bytes() {
                value.extend([HEX[usize::from(byte >> 4)], HEX[usize::from(byte & 0xf)]]);
            }
        }
        value.push(b':');
        value.extend_from_slice(self.bootstrap);
        value.push(b':');
        value.extend_from_slice(self.program);
        value
    }

    /// Decodes a `NAME=VALUE` environment entry, or returns `None` if it is
    /// not [`LAUNCH_ENV_NAME`].
    #[must_use]
    pub fn from_env_entry(entry: &'a [u8]) -> Option<Self> {
        let value = entry.strip_prefix(LAUNCH_ENV_NAME)?.strip_prefix(b"=")?;
        // Only the program may contain `:`.
        let mut fields = value.splitn(4, |&byte| byte == b':');
        let mode = fields.next()?;
        let sigmask = match fields.next()? {
            b"" => None,
            hex => Some(u64::from_str_radix(core::str::from_utf8(hex).ok()?, 16).ok()?),
        };
        Some(Self { mode, sigmask, bootstrap: fields.next()?, program: fields.next()? })
    }
}

/// Encodes the bootstrap, leaking it into `allocator`.
#[must_use]
pub fn encode_bootstrap<'a, A: Allocator + Clone + 'a>(
    conf: &AccessChannelConf<'_>,
    allocator: A,
) -> &'a [u8] {
    crate::codec::encode(conf, allocator)
}

/// Decodes the bootstrap. The result borrows bytes leaked into `allocator`.
///
/// # Errors
///
/// Returns an error if `encoded` is not a bootstrap.
pub fn decode_bootstrap<'a, A: Allocator + 'a>(
    encoded: &[u8],
    allocator: A,
) -> Result<AccessChannelConf<'a>, DecodeError> {
    crate::codec::decode(encoded, allocator)
}

#[cfg(test)]
mod tests {
    use allocator_api2::alloc::Global;

    use super::Launch;

    #[test]
    fn launch_round_trips_a_program_with_colons() {
        for sigmask in [None, Some(0), Some(0x8000_0000_0001_2345)] {
            let launch =
                Launch { mode: b"nested", sigmask, bootstrap: b"AbC+/=", program: b"/a:b/c" };
            let mut entry = b"FSPY_LAUNCH=".to_vec();
            entry.extend_from_slice(&launch.encode_in(Global));
            let decoded = Launch::from_env_entry(&entry).unwrap();
            assert_eq!(
                (decoded.mode, decoded.sigmask, decoded.bootstrap, decoded.program),
                (&b"nested"[..], sigmask, &b"AbC+/="[..], &b"/a:b/c"[..])
            );
        }
        assert!(Launch::from_env_entry(b"FSPY_LAUNCHED=root::x:y").is_none());
    }
}
