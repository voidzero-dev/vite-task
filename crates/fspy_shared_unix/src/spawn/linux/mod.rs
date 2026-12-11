#[cfg(not(target_env = "musl"))]
use std::{ffi::OsStr, fs::File, os::unix::ffi::OsStrExt as _, path::Path};

use allocator_api2::alloc::Allocator;
use fspy_exec::Exec;
use fspy_seccomp_unotify::{payload::SeccompPayload, target::install_target};
#[cfg(not(target_env = "musl"))]
use memmap2::Mmap;

#[cfg(not(target_env = "musl"))]
use super::env::{append_path_env, ensure_env};
#[cfg(not(target_env = "musl"))]
use crate::elf;
use crate::payload::{EncodedPayload, PAYLOAD_ENV_NAME};

const LD_PRELOAD: &str = "LD_PRELOAD";

pub struct PreExec(SeccompPayload);
impl PreExec {
    /// Installs the seccomp unotify filter for the current process.
    ///
    /// # Errors
    ///
    /// Returns an error if the seccomp filter installation fails.
    pub fn run(&self) -> nix::Result<()> {
        install_target(&self.0)
    }
}

pub fn handle_exec<A: Allocator + Clone>(
    command: &mut Exec<A>,
    encoded_payload: &EncodedPayload,
) -> nix::Result<Option<PreExec>> {
    // On musl targets, LD_PRELOAD is not available (cdylib not supported).
    // Always use seccomp-based tracking instead.
    #[cfg(not(target_env = "musl"))]
    {
        let io_to_nix =
            |io_error| nix::Error::try_from(io_error).unwrap_or(nix::Error::UnknownErrno);
        // `resolve` has checked that the program is executable.
        let executable =
            File::open(Path::new(OsStr::from_bytes(&command.program))).map_err(io_to_nix)?;
        // SAFETY: The file descriptor is valid and we only read from the mapping.
        let executable_mmap = unsafe { Mmap::map(&executable) }.map_err(io_to_nix)?;
        if elf::is_dynamically_linked_to_libc(executable_mmap)? {
            // Append (don't overwrite) so a user-provided LD_PRELOAD keeps
            // working. fspy's shim goes last so user preloads that
            // short-circuit a libc call stay invisible to fspy — what the
            // OS actually executed is what we want to record.
            append_path_env(
                &mut command.envs,
                LD_PRELOAD,
                encoded_payload.payload.preload_path.as_os_str().as_bytes(),
            );
            ensure_env(&mut command.envs, PAYLOAD_ENV_NAME, encoded_payload.encoded_string)?;
            return Ok(None);
        }
    }

    command
        .envs
        .retain(|(name, _)| name != LD_PRELOAD.as_bytes() && name != PAYLOAD_ENV_NAME.as_bytes());
    Ok(Some(PreExec(encoded_payload.payload.seccomp_payload.clone())))
}
