#[path = "./macos.rs"]
mod os_specific;

mod env;

use std::{alloc::Allocator, ffi::OsStr, os::unix::ffi::OsStrExt, path::Path};

use fspy_exec::{Exec, ExecResolveConfig};
#[doc(hidden)]
pub use os_specific::COREUTILS_FUNCTIONS as COREUTILS_FUNCTIONS_FOR_TEST;
pub use os_specific::inject;

use crate::payload::EncodedPayload;

const fn to_nix(errno: fspy_nostd::Error) -> nix::Error {
    nix::Error::from_raw(errno.raw_os_error())
}

/// Handles exec command resolution and injection
///
/// Resolves the program path and prepares the command for execution with
/// the environment variables that inject the preload library.
///
/// # Errors
///
/// Returns an error if:
/// - Program resolution fails (see [`Exec::resolve`] error variants, such as `ENOENT` (file not found) or `EACCES` (permission denied))
/// - Environment variable operations fail (e.g., `ensure_env` may return `EINVAL` if an existing value conflicts)
/// - Platform-specific errors from [`inject`]
pub fn handle_exec<A: Allocator + Clone>(
    command: &mut Exec<A>,
    config: ExecResolveConfig,
    encoded_payload: &EncodedPayload,
    mut on_path_read: impl FnMut(&Path),
) -> nix::Result<()> {
    let cwd = config.cwd();
    // The real exec that follows opens the program itself.
    drop(
        command
            .resolve(|path| on_path_read(Path::new(OsStr::from_bytes(path))), config)
            .map_err(to_nix)?,
    );

    inject(command, cwd, encoded_payload)
}
