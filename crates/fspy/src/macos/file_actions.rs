//! Startup layout verification for macOS `posix_spawn_file_actions_t`.

use std::{
    ffi::{CStr, c_char, c_int, c_void},
    mem::MaybeUninit,
};

use fspy_shared_unix::spawn::{ChdirAction, chdir_actions};

/// Verifies at runtime that libSystem's opaque `posix_spawn_file_actions_t`
/// matches the XNU `struct _posix_spawn_file_actions` layout parsed by
/// [`chdir_actions`].
///
/// Probes three `_np` actions (growing past XNU's initial two-slot allocation)
/// plus the POSIX.1-2024 `addchdir` / `addfchdir` symbols when present (macOS
/// 26+), checking the header, element stride, action discriminants, path
/// offset, and descriptor offset against the running OS.
#[must_use]
pub(super) fn verify_file_actions_layout() -> bool {
    const PATH_1: &CStr = c"/fspy_probe_chdir_1";
    const PATH_2: &CStr = c"/fspy_probe_chdir_2";
    const PATH_STD: &CStr = c"/fspy_probe_chdir_std";
    const PROBE_FD_NP: c_int = 123;
    const PROBE_FD_STD: c_int = 124;

    type AddChdirFn =
        unsafe extern "C" fn(*mut libc::posix_spawn_file_actions_t, *const c_char) -> c_int;
    type AddFchdirFn = unsafe extern "C" fn(*mut libc::posix_spawn_file_actions_t, c_int) -> c_int;

    let mut file_actions = MaybeUninit::<libc::posix_spawn_file_actions_t>::uninit();
    // SAFETY: `file_actions` points to writable storage for initialization.
    if unsafe { libc::posix_spawn_file_actions_init(file_actions.as_mut_ptr()) } != 0 {
        return false;
    }
    let fa_ptr = file_actions.as_mut_ptr();
    let verified = (|| {
        // SAFETY: `fa_ptr` was initialized above and all probe C strings are
        // static NUL-terminated strings.
        unsafe {
            if libc::posix_spawn_file_actions_addchdir_np(fa_ptr, PATH_1.as_ptr()) != 0 {
                return false;
            }
            if libc::posix_spawn_file_actions_addfchdir_np(fa_ptr, PROBE_FD_NP) != 0 {
                return false;
            }
            if libc::posix_spawn_file_actions_addchdir_np(fa_ptr, PATH_2.as_ptr()) != 0 {
                return false;
            }

            let path_chdir_sym =
                libc::dlsym(libc::RTLD_DEFAULT, c"posix_spawn_file_actions_addchdir".as_ptr());
            let probed_path_chdir = !path_chdir_sym.is_null();
            if probed_path_chdir {
                let add_path_chdir =
                    core::mem::transmute::<*mut c_void, AddChdirFn>(path_chdir_sym);
                if add_path_chdir(fa_ptr, PATH_STD.as_ptr()) != 0 {
                    return false;
                }
            }

            let fd_chdir_sym =
                libc::dlsym(libc::RTLD_DEFAULT, c"posix_spawn_file_actions_addfchdir".as_ptr());
            let probed_fd_chdir = !fd_chdir_sym.is_null();
            if probed_fd_chdir {
                let add_fd_chdir = core::mem::transmute::<*mut c_void, AddFchdirFn>(fd_chdir_sym);
                if add_fd_chdir(fa_ptr, PROBE_FD_STD) != 0 {
                    return false;
                }
            }

            let Ok(mut acts) = chdir_actions(&*fa_ptr) else {
                return false;
            };
            let matches_path_chdir = |act: Option<fspy_nostd::Result<ChdirAction<'_>>>,
                                      expected: &CStr| {
                matches!(
                    act,
                    Some(Ok(ChdirAction::Chdir(path)))
                        if path.as_units_with_nul() == expected.to_bytes_with_nul()
                )
            };
            let matches_fd_chdir = |act: Option<fspy_nostd::Result<ChdirAction<'_>>>,
                                    expected: c_int| {
                matches!(act, Some(Ok(ChdirAction::Fchdir(fd))) if fd == expected)
            };

            if !matches_path_chdir(acts.next(), PATH_1)
                || !matches_fd_chdir(acts.next(), PROBE_FD_NP)
                || !matches_path_chdir(acts.next(), PATH_2)
            {
                return false;
            }
            if probed_path_chdir && !matches_path_chdir(acts.next(), PATH_STD) {
                return false;
            }
            if probed_fd_chdir && !matches_fd_chdir(acts.next(), PROBE_FD_STD) {
                return false;
            }
            acts.next().is_none()
        }
    })();
    // SAFETY: `fa_ptr` was initialized above and is destroyed once.
    let _ = unsafe { libc::posix_spawn_file_actions_destroy(fa_ptr) };
    verified
}

#[cfg(test)]
mod tests {
    use super::verify_file_actions_layout;

    #[test]
    fn layout_probe_succeeds() {
        assert!(verify_file_actions_layout());
    }
}
