mod exec;
mod file_actions;
mod posix_spawn;

use core::ffi::CStr;

/// The caller's `PATH`, which `execvp`, `execlp`, `execvpe` and
/// `posix_spawnp` search.
fn caller_path() -> Option<&'static [u8]> {
    // SAFETY: the name is a NUL-terminated C string.
    let value = unsafe { libc::getenv(c"PATH".as_ptr()) };
    // SAFETY: `getenv` returned NULL or a NUL-terminated string owned by the
    // environment.
    (!value.is_null()).then(|| unsafe { CStr::from_ptr(value) }.to_bytes())
}
