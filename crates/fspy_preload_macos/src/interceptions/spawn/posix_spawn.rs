use fspy_exec::{ExecResolveConfig, RawExec};
use libc::{c_char, c_int};

use super::{caller_path, file_actions::open_directory};
use crate::{
    client::{global_client, preserve_errno},
    macros::intercept,
};

type PosixSpawnFn = unsafe extern "C" fn(
    pid: *mut libc::pid_t,
    prog: *const c_char,
    file_actions: *const libc::posix_spawn_file_actions_t,
    attrp: *const libc::posix_spawnattr_t,
    argv: *const *mut c_char,
    envp: *const *mut c_char,
) -> libc::c_int;

#[expect(
    clippy::too_many_arguments,
    reason = "mirrors the posix_spawn(3) signature which requires all these parameters"
)]
unsafe fn handle_posix_spawn(
    config: ExecResolveConfig,
    original: PosixSpawnFn,
    pid: *mut libc::pid_t,
    file: *const c_char,
    file_actions: *const libc::posix_spawn_file_actions_t,
    attrp: *const libc::posix_spawnattr_t,
    argv: *const *mut c_char,
    envp: *const *mut c_char,
) -> c_int {
    if file.is_null() {
        // There is no program to resolve or report. The original deals with
        // the null pointer.
        // SAFETY: the caller's arguments are forwarded unchanged
        return unsafe { original(pid, file, file_actions, attrp, argv, envp) };
    }
    let Some(client) = global_client() else {
        // No payload: the preload was loaded without a tracking session.
        // SAFETY: the caller's arguments are forwarded unchanged
        return unsafe { original(pid, file, file_actions, attrp, argv, envp) };
    };

    #[expect(clippy::disallowed_methods, reason = "the interception's one bump")]
    let arena = fspy_os::pooled_bump();
    let raw_exec = RawExec { prog: file, argv: argv.cast(), envp: envp.cast() };
    let handled = preserve_errno(|| {
        // The child changes its directory before it finds the program.
        let directory = if client.spawn_file_actions_layout_verified() {
            // SAFETY: `file_actions` is null or valid for this `posix_spawn`
            // call, its layout was verified by `SpyImpl::init`, and any
            // `PSFA_FCHDIR` descriptors stay open for the duration of this call.
            unsafe { open_directory(file_actions.as_ref())? }
        } else {
            None
        };
        let config =
            directory.as_ref().map_or(config, |directory| config.with_cwd(directory.as_fd()));
        // SAFETY: file, argv, and envp are valid pointers forwarded from the interposed posix_spawn(p) function
        unsafe { client.handle_exec(config, raw_exec, &arena) }
        // `directory` closes here, before spawning the child and while `errno` is preserved.
    });
    let raw_command = match handled {
        Ok(raw_command) => raw_command,
        Err(error) => return error.raw_os_error(),
    };
    // SAFETY: the caller's pointers are forwarded unchanged, and raw_command's
    // strings and arrays live in `arena`, which outlives the call
    unsafe {
        original(
            pid,
            raw_command.prog,
            file_actions,
            attrp,
            raw_command.argv.cast(),
            raw_command.envp.cast(),
        )
    }
}

intercept!(posix_spawnp(64): PosixSpawnFn);
unsafe extern "C" fn posix_spawnp(
    pid: *mut libc::pid_t,
    file: *const c_char,
    file_actions: *const libc::posix_spawn_file_actions_t,
    attrp: *const libc::posix_spawnattr_t,
    argv: *const *mut c_char,
    envp: *const *mut c_char,
) -> libc::c_int {
    if global_client().is_none() {
        // SAFETY: all arguments are valid pointers forwarded from the interposed posix_spawnp function
        return unsafe { posix_spawnp::original()(pid, file, file_actions, attrp, argv, envp) };
    }
    // SAFETY: all arguments are valid pointers forwarded from the interposed posix_spawnp function
    unsafe {
        handle_posix_spawn(
            ExecResolveConfig::search_path_enabled(caller_path()),
            posix_spawnp::original(),
            pid,
            file,
            file_actions,
            attrp,
            argv,
            envp,
        )
    }
}

intercept!(posix_spawn(64): PosixSpawnFn);
unsafe extern "C" fn posix_spawn(
    pid: *mut libc::pid_t,
    file: *const c_char,
    file_actions: *const libc::posix_spawn_file_actions_t,
    attrp: *const libc::posix_spawnattr_t,
    argv: *const *mut c_char,
    envp: *const *mut c_char,
) -> libc::c_int {
    if global_client().is_none() {
        // SAFETY: all arguments are valid pointers forwarded from the interposed posix_spawn function
        return unsafe { posix_spawn::original()(pid, file, file_actions, attrp, argv, envp) };
    }
    // SAFETY: all arguments are valid pointers forwarded from the interposed posix_spawn function
    unsafe {
        handle_posix_spawn(
            ExecResolveConfig::search_path_disabled(),
            posix_spawn::original(),
            pid,
            file,
            file_actions,
            attrp,
            argv,
            envp,
        )
    }
}
