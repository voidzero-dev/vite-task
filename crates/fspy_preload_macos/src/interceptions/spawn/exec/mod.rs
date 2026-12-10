use std::{
    ffi::{CStr, VaList},
    ptr::null,
};

use allocator_api2::{alloc::Allocator, vec::Vec};
use fspy_exec::{ExecResolveConfig, RawExec};
use fspy_shared::ipc::{IpcStr, TrackingLoss};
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
///
/// `untracked` performs the interposed call as the caller made it, through
/// that function's own original: `execvp` keeps its `PATH` search,
/// `execveat` its `dirfd` and flags, `fexecve` its descriptor. It runs when
/// the seccomp filter cannot be installed, so the process still execs,
/// untracked.
fn handle_exec(
    allocator: impl Allocator,
    config: ExecResolveConfig,
    prog: *const libc::c_char,
    argv: *const *const libc::c_char,
    envp: *const *const libc::c_char,
    untracked: impl FnOnce() -> libc::c_int,
) -> libc::c_int {
    let client =
        global_client().expect("exec unexpectedly called before client initialized in ctor");
    // SAFETY: prog, argv, and envp are valid pointers to C strings/arrays forwarded from the interposed exec function
    let handled = unsafe { client.handle_exec(config, RawExec { prog, argv, envp }, &allocator) };
    let (raw_command, pre_exec) = match handled {
        Ok(handled) => handled,
        Err(errno) => {
            errno.set();
            return -1;
        }
    };
    if let Some(pre_exec) = pre_exec
        && let Err(errno) = pre_exec.run()
    {
        // The seccomp filter cannot be installed, for example in a sandbox
        // that denies the `seccomp` syscall. Mark the run's trace incomplete
        // so it is not cached, then run the interposed call untracked. Its
        // envp still carries LD_PRELOAD/FSPY_PAYLOAD, so each generation
        // tries tracking again on its own.
        // SAFETY: `raw_command.prog` is a valid NUL-terminated C string living
        // in `allocator` for the duration of this call.
        let program = IpcStr::from_bytes(unsafe { CStr::from_ptr(raw_command.prog) }.to_bytes());
        client.report_loss(TrackingLoss::SeccompInstallFailed { program, errno: errno as i32 });
        return untracked();
    }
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
    handle_exec(
        fspy_nostd_alloc::pooled_bump(),
        ExecResolveConfig::search_path_disabled(),
        prog,
        argv,
        envp,
        // SAFETY: the interposed execve's own arguments.
        || unsafe { execve::original()(prog, argv, envp) },
    )
}

intercept!(execl(64): unsafe extern "C" fn(path: *const c_char, arg0: *const c_char, ...) -> c_int);
unsafe extern "C" fn execl(path: *const c_char, arg: *const c_char, mut valist: ...) -> c_int {
    #[expect(
        clippy::no_effect_underscore_binding,
        reason = "suppresses unused warning on *::original"
    )]
    let _unused = execl::original;
    let arena = fspy_nostd_alloc::pooled_bump();
    // SAFETY: valist holds execl's NULL-terminated argument list after arg,
    // and environ() returns the valid process environment pointer
    let (argv, envp) = unsafe { (collect_argv(&arena, arg, &mut valist), environ()) };
    handle_exec(
        &arena,
        ExecResolveConfig::search_path_disabled(),
        path,
        argv.as_ptr(),
        envp,
        // A variadic original cannot be forwarded a collected argv;
        // execl is execv over the same argv.
        // SAFETY: argv is the NULL-terminated argument list execl was given.
        || unsafe { execv::original()(path, argv.as_ptr()) },
    )
}

intercept!(execlp(64): unsafe extern "C" fn(path: *const c_char, arg0: *const c_char, ...) -> c_int);
unsafe extern "C" fn execlp(path: *const c_char, arg: *const c_char, mut valist: ...) -> c_int {
    #[expect(
        clippy::no_effect_underscore_binding,
        reason = "suppresses unused warning on *::original"
    )]
    let _unused = execlp::original;
    let arena = fspy_nostd_alloc::pooled_bump();
    // SAFETY: valist holds execlp's NULL-terminated argument list after arg,
    // and environ() returns the valid process environment pointer
    let (argv, envp) = unsafe { (collect_argv(&arena, arg, &mut valist), environ()) };
    handle_exec(
        &arena,
        ExecResolveConfig::search_path_enabled(caller_path()),
        path,
        argv.as_ptr(),
        envp,
        // execlp is execvp over the same argv, PATH search included.
        // SAFETY: argv is the NULL-terminated argument list execlp was given.
        || unsafe { execvp::original()(path, argv.as_ptr()) },
    )
}

intercept!(execle(64): unsafe extern "C" fn(path: *const c_char, arg0: *const c_char, ...) -> c_int);
unsafe extern "C" fn execle(path: *const c_char, arg: *const c_char, mut valist: ...) -> c_int {
    #[expect(
        clippy::no_effect_underscore_binding,
        reason = "suppresses unused warning on *::original"
    )]
    let _unused = execle::original;
    let arena = fspy_nostd_alloc::pooled_bump();
    // SAFETY: valist holds execle's NULL-terminated argument list after arg,
    // followed by envp
    let (argv, envp) = unsafe {
        let argv = collect_argv(&arena, arg, &mut valist);
        (argv, valist.next_arg::<*const *const c_char>())
    };
    handle_exec(
        &arena,
        ExecResolveConfig::search_path_disabled(),
        path,
        argv.as_ptr(),
        envp,
        // execle is execve over the same argv and envp.
        // SAFETY: argv is the NULL-terminated argument list execle was given,
        // and envp is the environment it was given after the list.
        || unsafe { execve::original()(path, argv.as_ptr(), envp) },
    )
}

intercept!(execv(64): unsafe extern "C" fn(path: *const c_char, argv: *const *const c_char) -> c_int);
unsafe extern "C" fn execv(path: *const c_char, argv: *const *const c_char) -> c_int {
    // SAFETY: path, argv are valid pointers forwarded from the interposed function; environ() returns the process environment
    unsafe {
        handle_exec(
            fspy_nostd_alloc::pooled_bump(),
            ExecResolveConfig::search_path_disabled(),
            path,
            argv,
            environ(),
            || execv::original()(path, argv),
        )
    }
}

intercept!(execvp(64): unsafe extern "C" fn(
    prog: *const libc::c_char,
    argv: *const *const libc::c_char,
) -> c_int);
unsafe extern "C" fn execvp(prog: *const c_char, argv: *const *const c_char) -> c_int {
    handle_exec(
        fspy_nostd_alloc::pooled_bump(),
        ExecResolveConfig::search_path_enabled(caller_path()),
        prog,
        argv,
        // SAFETY: environ() returns the valid process environment pointer
        unsafe { environ() },
        // SAFETY: the interposed execvp's own arguments.
        || unsafe { execvp::original()(prog, argv) },
    )
}
