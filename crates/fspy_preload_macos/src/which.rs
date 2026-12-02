//! No-malloc `PATH` search for `execvp`, `execlp`, and `posix_spawnp`.

use allocator_api2::{alloc::Allocator, vec::Vec};
use bstr::BStr;
use fspy_nostd::{
    CStr, CWD, Error, Result, Thin,
    fs::{AccessFlags, faccessat},
};
use fspy_nostd_alloc::fs::resolve_path_at;

const NAME_MAX: usize = 255;
const DEFAULT_PATH: &[u8] = b"/usr/local/bin:/bin:/usr/bin";

fn getenv_path() -> &'static [u8] {
    // SAFETY: `c"PATH"` is a static NUL-terminated C string.
    let value = unsafe { ::libc::getenv(c"PATH".as_ptr()) };
    if value.is_null() {
        DEFAULT_PATH
    } else {
        // SAFETY: `getenv` returns a pointer to a NUL-terminated env value.
        unsafe { CStr::<Thin>::from_ptr(value.cast()) }.count().as_units()
    }
}

/// Runs `attempt` on `file`, or on each `PATH` candidate for it when `file` has
/// no `/`, the way Darwin's `execvP` and `posix_spawnp` retry:
/// <https://github.com/apple-oss-distributions/Libc/blob/main/gen/FreeBSD/exec.c>.
///
/// A candidate that fails with `ENOENT`, `ENOTDIR`, `ELOOP`, or
/// `ENAMETOOLONG`, or with another error while `stat` finds no file there,
/// moves on to the next one; `EACCES` on an existing file is remembered and
/// moves on too. `ENOEXEC` hands the candidate to `on_noexec` (`execvp`'s
/// `/bin/sh` fallback) and stops, as do `E2BIG`, `ENOMEM`, `ETXTBSY`, and any
/// other error on an existing file. `on_path_read` gets the absolute path of
/// every candidate tried.
///
/// # Errors
///
/// Returns the error that stopped the search, or `EACCES` if any candidate
/// failed with it and `ENOENT` otherwise.
pub fn try_path_candidates<A: Allocator + Clone>(
    file: &[u8],
    cwd: Option<&[u8]>,
    allocator: A,
    mut on_path_read: impl FnMut(&BStr),
    mut attempt: impl FnMut(CStr<'_, Thin>) -> Result<()>,
    mut on_noexec: impl FnMut(CStr<'_, Thin>) -> Result<()>,
) -> Result<()> {
    if file.is_empty() {
        return Err(Error::NOENT);
    }
    let mut seen_eacces = false;
    let mut candidate = Vec::new_in(allocator.clone());
    let mut try_candidate = |candidate: &[u8], seen_eacces: &mut bool| -> Option<Result<()>> {
        let c_candidate = CStr::from_units_with_nul(candidate)?.as_thin();
        if let Ok(Some(abs)) = resolve_path_at(&allocator, Some(CWD), c_candidate) {
            on_path_read(BStr::new(abs.as_units()));
        }
        let err = match attempt(c_candidate) {
            Ok(()) => return Some(Ok(())),
            Err(err) => err,
        };
        match err {
            Error::NOENT | Error::NOTDIR | Error::LOOP | Error::NAMETOOLONG => None,
            Error::NOEXEC => Some(on_noexec(c_candidate)),
            _ if [::libc::E2BIG, ::libc::ENOMEM, ::libc::ETXTBSY].contains(&err.raw_os_error()) => {
                Some(Err(err))
            }
            _ if !exists(c_candidate) => None,
            Error::ACCES => {
                *seen_eacces = true;
                None
            }
            _ => Some(Err(err)),
        }
    };

    if file.contains(&b'/') {
        candidate.extend_from_slice(file);
        candidate.push(0);
        if let Some(result) = try_candidate(&candidate, &mut seen_eacces) {
            return result;
        }
    } else {
        if file.len() > NAME_MAX {
            return Err(Error::NAMETOOLONG);
        }
        for dir in getenv_path().split(|&ch| ch == b':') {
            candidate.clear();
            if let Some(base) = cwd.filter(|_| !dir.starts_with(b"/")) {
                candidate.extend_from_slice(base);
                if candidate.last() != Some(&b'/') {
                    candidate.push(b'/');
                }
            }
            candidate.extend_from_slice(dir);
            if !dir.is_empty() && candidate.last() != Some(&b'/') {
                candidate.push(b'/');
            }
            candidate.extend_from_slice(file);
            candidate.push(0);
            if let Some(result) = try_candidate(&candidate, &mut seen_eacces) {
                return result;
            }
        }
    }
    Err(if seen_eacces { Error::ACCES } else { Error::NOENT })
}

/// Returns whether a file exists at `path`, following symlinks (Darwin
/// `execvP` checks with `stat`).
fn exists(path: CStr<'_, Thin>) -> bool {
    faccessat(CWD, path, AccessFlags::empty()).is_ok()
}
