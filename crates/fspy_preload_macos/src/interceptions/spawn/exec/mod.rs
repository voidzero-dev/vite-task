use alloc::vec::Vec;
use core::{alloc::Allocator, ffi::VaList, ptr::null};

use fspy_exec::{ExecResolveConfig, RawExec};
use libc::{c_char, c_int};

use super::caller_path;
use crate::{client::global_client, macros::intercept};

pub unsafe fn environ() -> *const *const c_char {
    // SAFETY: _NSGetEnviron() always returns a valid pointer to the process's environ on macOS
    unsafe { *(libc::_NSGetEnviron().cast()) }
}

/// Collects `arg` and the variadic arguments after it into the
/// NULL-terminated argv array that `execl`, `execlp` and `execle` take as a
/// list. The array lives in `allocator`, not libc's heap: exec may run in
/// the child of `fork()`, where malloc's lock may be held by a thread that
/// no longer exists. `va` is left past the terminator, where `execle` finds
/// `envp`.
///
/// # Safety
///
/// Unless `arg` is NULL, `va` must hold `*const c_char` arguments up to a
/// NULL pointer.
unsafe fn collect_argv<A: Allocator>(
    allocator: A,
    mut arg: *const c_char,
    va: &mut VaList<'_>,
) -> Vec<*const c_char, A> {
    let mut argv = Vec::new_in(allocator);
    while !arg.is_null() {
        argv.push(arg);
        // SAFETY: the caller guarantees the arguments continue up to a NULL pointer.
        arg = unsafe { va.next_arg() };
    }
    argv.push(null());
    argv
}

/// Resolves, reports, and performs a tracked exec.
fn handle_exec(
    allocator: impl Allocator,
    config: ExecResolveConfig,
    prog: *const libc::c_char,
    argv: *const *const libc::c_char,
    envp: *const *const libc::c_char,
) -> libc::c_int {
    if prog.is_null() {
        // There is no program to resolve or report: the kernel fails the call.
        // SAFETY: the caller's arguments are forwarded unchanged
        return unsafe { execve::original()(prog, argv, envp) };
    }
    let Some(client) = global_client() else {
        // No payload: the preload was loaded without a tracking session.
        // SAFETY: the caller's arguments are forwarded unchanged
        return unsafe { execve::original()(prog, argv, envp) };
    };
    // SAFETY: prog, argv, and envp are valid pointers to C strings/arrays forwarded from the interposed exec function
    let handled = unsafe { client.handle_exec(config, RawExec { prog, argv, envp }, &allocator) };
    let raw_command = match handled {
        Ok(raw_command) => raw_command,
        Err(error) => {
            // SAFETY: `__error` returns a valid pointer to the calling thread's errno
            unsafe { *libc::__error() = error.raw_os_error() };
            return -1;
        }
    };
    // SAFETY: raw_command's strings and arrays live in `allocator`, which outlives the call
    unsafe { execve::original()(raw_command.prog, raw_command.argv, raw_command.envp) }
}

intercept!(execve(64): unsafe extern "C" fn(
    prog: *const libc::c_char,
    argv: *const *const libc::c_char,
    envp: *const *const libc::c_char,
) -> libc::c_int);
unsafe extern "C" fn execve(
    prog: *const libc::c_char,
    argv: *const *const libc::c_char,
    envp: *const *const libc::c_char,
) -> libc::c_int {
    if global_client().is_none() {
        // SAFETY: the caller's arguments are forwarded unchanged
        return unsafe { execve::original()(prog, argv, envp) };
    }
    #[expect(clippy::disallowed_methods, reason = "the interception's one bump")]
    let arena = fspy_os::pooled_bump();
    handle_exec(&arena, ExecResolveConfig::search_path_disabled(), prog, argv, envp)
}

intercept!(execl(64): unsafe extern "C" fn(path: *const c_char, arg0: *const c_char, ...) -> c_int);
unsafe extern "C" fn execl(path: *const c_char, arg: *const c_char, mut valist: ...) -> c_int {
    #[expect(
        clippy::no_effect_underscore_binding,
        reason = "suppresses unused warning on *::original"
    )]
    let _unused = execl::original;
    if global_client().is_none() {
        // SAFETY: the caller's arguments are forwarded unchanged
        return unsafe { execl::original()(path, arg, valist) };
    }
    #[expect(clippy::disallowed_methods, reason = "the interception's one bump")]
    let arena = fspy_os::pooled_bump();
    // SAFETY: valist holds execl's NULL-terminated argument list after arg,
    // and environ() returns the valid process environment pointer
    let (argv, envp) = unsafe { (collect_argv(&arena, arg, &mut valist), environ()) };
    handle_exec(&arena, ExecResolveConfig::search_path_disabled(), path, argv.as_ptr(), envp)
}

intercept!(execlp(64): unsafe extern "C" fn(path: *const c_char, arg0: *const c_char, ...) -> c_int);
unsafe extern "C" fn execlp(path: *const c_char, arg: *const c_char, mut valist: ...) -> c_int {
    #[expect(
        clippy::no_effect_underscore_binding,
        reason = "suppresses unused warning on *::original"
    )]
    let _unused = execlp::original;
    if global_client().is_none() {
        // SAFETY: the caller's arguments are forwarded unchanged
        return unsafe { execlp::original()(path, arg, valist) };
    }
    #[expect(clippy::disallowed_methods, reason = "the interception's one bump")]
    let arena = fspy_os::pooled_bump();
    // SAFETY: valist holds execlp's NULL-terminated argument list after arg,
    // and environ() returns the valid process environment pointer
    let (argv, envp) = unsafe { (collect_argv(&arena, arg, &mut valist), environ()) };
    handle_exec(
        &arena,
        ExecResolveConfig::search_path_enabled(caller_path()),
        path,
        argv.as_ptr(),
        envp,
    )
}

intercept!(execle(64): unsafe extern "C" fn(path: *const c_char, arg0: *const c_char, ...) -> c_int);
unsafe extern "C" fn execle(path: *const c_char, arg: *const c_char, mut valist: ...) -> c_int {
    #[expect(
        clippy::no_effect_underscore_binding,
        reason = "suppresses unused warning on *::original"
    )]
    let _unused = execle::original;
    if global_client().is_none() {
        // SAFETY: the caller's arguments are forwarded unchanged
        return unsafe { execle::original()(path, arg, valist) };
    }
    #[expect(clippy::disallowed_methods, reason = "the interception's one bump")]
    let arena = fspy_os::pooled_bump();
    // SAFETY: valist holds execle's NULL-terminated argument list after arg,
    // followed by envp
    let (argv, envp) = unsafe {
        let argv = collect_argv(&arena, arg, &mut valist);
        (argv, valist.next_arg::<*const *const c_char>())
    };
    handle_exec(&arena, ExecResolveConfig::search_path_disabled(), path, argv.as_ptr(), envp)
}

intercept!(execv(64): unsafe extern "C" fn(path: *const c_char, argv: *const *const c_char) -> c_int);
unsafe extern "C" fn execv(path: *const c_char, argv: *const *const c_char) -> c_int {
    #[expect(
        clippy::no_effect_underscore_binding,
        reason = "suppresses unused warning on *::original"
    )]
    let _unused = execv::original;
    if global_client().is_none() {
        // SAFETY: path, argv are valid pointers forwarded from the interposed function
        return unsafe { execv::original()(path, argv) };
    }
    #[expect(clippy::disallowed_methods, reason = "the interception's one bump")]
    let arena = fspy_os::pooled_bump();
    // SAFETY: path, argv are valid pointers forwarded from the interposed function; environ() returns the process environment
    unsafe { handle_exec(&arena, ExecResolveConfig::search_path_disabled(), path, argv, environ()) }
}

intercept!(execvp(64): unsafe extern "C" fn(
    prog: *const libc::c_char,
    argv: *const *const libc::c_char,
) -> c_int);
unsafe extern "C" fn execvp(prog: *const c_char, argv: *const *const c_char) -> c_int {
    #[expect(
        clippy::no_effect_underscore_binding,
        reason = "suppresses unused warning on *::original"
    )]
    let _unused = execvp::original;
    if global_client().is_none() {
        // SAFETY: the caller's arguments are forwarded unchanged
        return unsafe { execvp::original()(prog, argv) };
    }
    #[expect(clippy::disallowed_methods, reason = "the interception's one bump")]
    let arena = fspy_os::pooled_bump();
    handle_exec(
        &arena,
        ExecResolveConfig::search_path_enabled(caller_path()),
        prog,
        argv,
        // SAFETY: environ() returns the valid process environment pointer
        unsafe { environ() },
    )
}
