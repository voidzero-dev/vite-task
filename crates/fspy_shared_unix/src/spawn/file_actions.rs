//! Parses directory changes from a macOS `posix_spawn_file_actions_t`.
//!
//! When `posix_spawn` runs `file_actions`, the kernel applies `PSFA_CHDIR` and
//! `PSFA_FCHDIR` before looking up a relative program or `#!` interpreter.
//! libSystem exposes no public getter for `posix_spawn_file_actions_t`, so we
//! read XNU's `struct _posix_spawn_file_actions` (the syscall ABI in
//! `bsd/sys/spawn_internal.h` passed verbatim to `SYS_posix_spawn`) directly,
//! after the supervisor verifies this layout once at startup.
//!
//! Reading the action array directly handles both the deprecated `_np` APIs and
//! macOS 26's POSIX.1-2024 `posix_spawn_file_actions_addchdir` / `addfchdir`
//! without weak-linking or a global side-table, works even when the opaque
//! pointer is moved by value, needs no locks or allocations, and preserves
//! XNU's exact action order.

use core::{
    ffi::{c_int, c_void},
    mem::{ManuallyDrop, align_of, offset_of, size_of},
    slice,
};

use fspy_nostd::{CStr, Error, Fat, Result, fs::PATH_MAX};

/// `PSFA_CHDIR` from XNU `bsd/sys/spawn_internal.h`.
const PSFA_CHDIR: c_int = 5;
/// `PSFA_FCHDIR` from XNU `bsd/sys/spawn_internal.h`.
const PSFA_FCHDIR: c_int = 6;

/// `psfaa_openargs` arm of `struct _psfa_action` — only included so
/// [`RawAction`] matches XNU's exact element stride (`1040` bytes).
#[repr(C)]
struct RawOpenArgs {
    oflag: c_int,
    mode: libc::mode_t,
    path: [u8; PATH_MAX],
}

#[repr(C)]
union RawActionArgs {
    open: ManuallyDrop<RawOpenArgs>,
    dup2_newfiledes: c_int,
    chdir_path: [u8; PATH_MAX],
}

/// One action record (`_psfa_action_t`) from XNU `bsd/sys/spawn_internal.h`.
#[repr(C)]
struct RawAction {
    action_type: c_int,
    filedes: c_int,
    args: RawActionArgs,
}

/// Header of `struct _posix_spawn_file_actions` from XNU
/// `bsd/sys/spawn_internal.h`, immediately followed by `psfa_act_acts[]`.
#[repr(C)]
struct RawFileActionsHeader {
    alloc: c_int,
    count: c_int,
}

// Sanity-check our Rust struct definitions against the Darwin 64-bit
// (`arm64` / `x86_64`) syscall ABI; the supervisor's startup probe is the
// authoritative runtime check against the running OS.
const _: () = {
    assert!(PATH_MAX == 1024);
    assert!(size_of::<libc::mode_t>() == 2);
    assert!(size_of::<RawFileActionsHeader>() == 8);
    assert!(align_of::<RawAction>() == 4);
    assert!(size_of::<RawAction>() == 1040);
    assert!(offset_of!(RawAction, action_type) == 0);
    assert!(offset_of!(RawAction, filedes) == 4);
    assert!(offset_of!(RawAction, args) == 8);
};

/// One directory-changing action inside a macOS `posix_spawn_file_actions_t`.
#[derive(Clone, Copy)]
pub enum ChdirAction<'a> {
    /// `PSFA_CHDIR`: change directory to the given path.
    Chdir(CStr<'a, Fat>),
    /// `PSFA_FCHDIR`: change directory to the given parent file descriptor.
    Fchdir(c_int),
}

/// Iterator over the `PSFA_CHDIR` and `PSFA_FCHDIR` actions inside a
/// `posix_spawn_file_actions_t`, returned by [`chdir_actions`].
pub struct ChdirActions<'a> {
    iter: slice::Iter<'a, RawAction>,
}

impl<'a> Iterator for ChdirActions<'a> {
    type Item = Result<ChdirAction<'a>>;

    fn next(&mut self) -> Option<Self::Item> {
        for action in self.iter.by_ref() {
            match action.action_type {
                PSFA_CHDIR => {
                    return Some(
                        action_chdir_path(action).map(ChdirAction::Chdir).ok_or(Error::INVAL),
                    );
                }
                PSFA_FCHDIR => return Some(Ok(ChdirAction::Fchdir(action.filedes))),
                _ => {}
            }
        }
        None
    }
}

/// Extracts the NUL-terminated path from a `PSFA_CHDIR` action, or `None` if
/// the fixed-size buffer has no NUL terminator.
fn action_chdir_path(action: &RawAction) -> Option<CStr<'_, Fat>> {
    debug_assert_eq!(action.action_type, PSFA_CHDIR);
    // SAFETY: `action.action_type == PSFA_CHDIR`, so `chdir_path` is active.
    let path_buf = unsafe { &action.args.chdir_path };
    let nul = path_buf.iter().position(|&byte| byte == 0)?;
    // SAFETY: `path_buf[..=nul]` ends with its first and only NUL byte.
    Some(unsafe { CStr::<Fat>::from_units_with_nul_unchecked(&path_buf[..=nul]) })
}

/// Returns an iterator over the `PSFA_CHDIR` and `PSFA_FCHDIR` actions inside
/// `file_actions` in XNU's exact order.
///
/// Yields nothing if `file_actions` is empty (null inner pointer or zero
/// actions).
///
/// # Errors
///
/// Returns [`Error::INVAL`] if the `file_actions` header is misaligned or has
/// a negative count or count greater than its allocated capacity.
///
/// # Safety
///
/// `file_actions` must be a valid initialized (or null-pointer)
/// `posix_spawn_file_actions_t` whose internal layout matches XNU's
/// `struct _posix_spawn_file_actions`, and must not be mutated during `'a`.
pub unsafe fn chdir_actions(
    file_actions: &libc::posix_spawn_file_actions_t,
) -> Result<ChdirActions<'_>> {
    let raw: *const c_void = *file_actions;
    if raw.is_null() {
        return Ok(ChdirActions { iter: [].iter() });
    }
    let header_ptr = raw.cast::<RawFileActionsHeader>();
    if !header_ptr.is_aligned() {
        return Err(Error::INVAL);
    }
    // SAFETY: caller guarantees `raw` points to libSystem's
    // `struct _posix_spawn_file_actions` and is immutable for this borrow.
    let header = unsafe { &*header_ptr };
    if header.count == 0 {
        return Ok(ChdirActions { iter: [].iter() });
    }
    if header.count < 0 || header.count > header.alloc {
        return Err(Error::INVAL);
    }
    let count = usize::try_from(header.count).map_err(|_| Error::INVAL)?;
    // SAFETY: `header.count <= header.alloc` action entries immediately follow
    // `RawFileActionsHeader`, and `size_of::<RawFileActionsHeader>()` is a
    // multiple of `align_of::<RawAction>()`.
    let slice = unsafe { slice::from_raw_parts(header_ptr.add(1).cast::<RawAction>(), count) };
    Ok(ChdirActions { iter: slice.iter() })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn malformed_blob_returns_einval() {
        #[repr(C)]
        struct FakeFileActions {
            header: RawFileActionsHeader,
            action: RawAction,
        }

        // `count > alloc`
        let mut bad_count = FakeFileActions {
            header: RawFileActionsHeader { alloc: 1, count: 2 },
            action: RawAction {
                action_type: PSFA_CHDIR,
                filedes: 0,
                args: RawActionArgs { chdir_path: [0; PATH_MAX] },
            },
        };
        let fa: libc::posix_spawn_file_actions_t = (&raw mut bad_count).cast();
        // SAFETY: `fa` points to a valid `FakeFileActions` for the duration of this call.
        assert_eq!(unsafe { chdir_actions(&fa) }.err(), Some(Error::INVAL));

        // `PSFA_CHDIR` missing NUL terminator
        let mut no_nul = FakeFileActions {
            header: RawFileActionsHeader { alloc: 1, count: 1 },
            action: RawAction {
                action_type: PSFA_CHDIR,
                filedes: 0,
                args: RawActionArgs { chdir_path: [b'a'; PATH_MAX] },
            },
        };
        let fa: libc::posix_spawn_file_actions_t = (&raw mut no_nul).cast();
        // SAFETY: `fa` points to a valid `FakeFileActions` for the duration of this call.
        let mut iter = unsafe { chdir_actions(&fa) }.unwrap();
        assert_eq!(iter.next().unwrap().err(), Some(Error::INVAL));
    }
}
