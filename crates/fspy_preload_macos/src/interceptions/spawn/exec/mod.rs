use std::{ffi::VaList, ptr::null};

use allocator_api2::{alloc::Allocator, vec::Vec};
use fspy_nostd::{CStr, Error, Result, Thin};
use fspy_shared::ipc::AccessMode;
use fspy_shared_unix::RawExec;
use libc::{c_char, c_int};

use crate::{
    client::{global_client, set_errno},
    macros::intercept,
    which,
};

unsafe fn environ() -> *const *const c_char {
    // SAFETY: `_NSGetEnviron()` always returns a valid pointer to the process's `environ`.
    unsafe { *(libc::_NSGetEnviron().cast()) }
}

/// Collects `arg` and the variadic arguments after it into a NULL-terminated
/// argv array in `allocator` (never touching libc malloc).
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
        // SAFETY: caller guarantees arguments continue up to a NULL pointer.
        arg = unsafe { va.next_arg() };
    }
    argv.push(null());
    argv
}

fn handle_exec(
    allocator: impl Allocator,
    search_path: bool,
    prog: *const c_char,
    argv: *const *const c_char,
    envp: *const *const c_char,
) -> c_int {
    let client =
        global_client().expect("exec unexpectedly called before client initialized in ctor");
    let allocator = &allocator;
    // Prepares and runs one candidate; returns only when the exec fails.
    let exec_program = |prog: *const c_char, argv: *const *const c_char| -> Result<()> {
        // SAFETY: prog, argv, and envp are forwarded from the interposed exec call.
        let raw = unsafe { client.handle_exec(RawExec { prog, argv, envp }, allocator) }?;
        // SAFETY: `raw` points into `allocator`, which outlives this call.
        unsafe { execve::original()(raw.prog, raw.argv, raw.envp) };
        Err(Error::last_os_error())
    };
    let err = if search_path && !prog.is_null() {
        // SAFETY: a non-null `prog` is the caller's NUL-terminated file name.
        let file = unsafe { CStr::<Thin>::from_ptr(prog.cast()) }.count();
        let result = which::try_path_candidates(
            file.as_units(),
            None,
            allocator,
            |candidate| client.send_path(AccessMode::Read, candidate),
            |candidate| exec_program(candidate.as_ptr().cast(), argv),
            // Like Darwin `execvp`, run a file without a recognized format with
            // `/bin/sh`, through the same preparation (SIP copy, tracking).
            |candidate| {
                // SAFETY: `argv` is the caller's NULL-terminated argument array.
                let shell_argv = unsafe { shell_argv(allocator, candidate, argv) };
                exec_program(c"/bin/sh".as_ptr(), shell_argv.as_ptr())
            },
        );
        result.err().unwrap_or(Error::NOENT)
    } else {
        exec_program(prog, argv).err().unwrap_or(Error::NOENT)
    };
    set_errno(err);
    -1
}

/// Builds `sh <script> <argv[1..]>`, the argument list Darwin `execvp` passes
/// to `/bin/sh` for a file without a recognized format.
///
/// # Safety
///
/// `argv` must be NULL or a NULL-terminated array of C strings.
unsafe fn shell_argv<A: Allocator>(
    allocator: A,
    script: CStr<'_, Thin>,
    argv: *const *const c_char,
) -> Vec<*const c_char, A> {
    let mut shell_argv = Vec::new_in(allocator);
    shell_argv.push(c"sh".as_ptr());
    shell_argv.push(script.as_ptr().cast());
    // SAFETY: a non-null `argv` is readable up to its NULL terminator.
    if !argv.is_null() && !unsafe { argv.read() }.is_null() {
        // Skip `argv[0]`, which `sh` and the script name replace.
        // SAFETY: `argv[0]` is non-null, so `argv[1]` is in bounds.
        let mut arg = unsafe { argv.add(1) };
        // SAFETY: every element up to the NULL terminator is readable.
        while !unsafe { arg.read() }.is_null() {
            // SAFETY: as above.
            shell_argv.push(unsafe { arg.read() });
            // SAFETY: `arg` is not the terminator, so the next element is in bounds.
            arg = unsafe { arg.add(1) };
        }
    }
    shell_argv.push(null());
    shell_argv
}

intercept!(execve(64): unsafe extern "C" fn(
    prog: *const c_char,
    argv: *const *const c_char,
    envp: *const *const c_char,
) -> c_int);
unsafe extern "C" fn execve(
    prog: *const c_char,
    argv: *const *const c_char,
    envp: *const *const c_char,
) -> c_int {
    handle_exec(fspy_nostd_alloc::pooled_bump(), false, prog, argv, envp)
}

intercept!(execl(64): unsafe extern "C" fn(path: *const c_char, arg0: *const c_char, ...) -> c_int);
unsafe extern "C" fn execl(path: *const c_char, arg: *const c_char, mut valist: ...) -> c_int {
    let arena = fspy_nostd_alloc::pooled_bump();
    // SAFETY: valist holds execl's NULL-terminated argument list after arg.
    let (argv, envp) = unsafe { (collect_argv(&arena, arg, &mut valist), environ()) };
    handle_exec(&arena, false, path, argv.as_ptr(), envp)
}

intercept!(execlp(64): unsafe extern "C" fn(path: *const c_char, arg0: *const c_char, ...) -> c_int);
unsafe extern "C" fn execlp(path: *const c_char, arg: *const c_char, mut valist: ...) -> c_int {
    let arena = fspy_nostd_alloc::pooled_bump();
    // SAFETY: valist holds execlp's NULL-terminated argument list after arg.
    let (argv, envp) = unsafe { (collect_argv(&arena, arg, &mut valist), environ()) };
    handle_exec(&arena, true, path, argv.as_ptr(), envp)
}

intercept!(execle(64): unsafe extern "C" fn(path: *const c_char, arg0: *const c_char, ...) -> c_int);
unsafe extern "C" fn execle(path: *const c_char, arg: *const c_char, mut valist: ...) -> c_int {
    let arena = fspy_nostd_alloc::pooled_bump();
    // SAFETY: valist holds execle's NULL-terminated argument list followed by envp.
    let (argv, envp) = unsafe {
        let argv = collect_argv(&arena, arg, &mut valist);
        (argv, valist.next_arg::<*const *const c_char>())
    };
    handle_exec(&arena, false, path, argv.as_ptr(), envp)
}

intercept!(execv(64): unsafe extern "C" fn(path: *const c_char, argv: *const *const c_char) -> c_int);
unsafe extern "C" fn execv(path: *const c_char, argv: *const *const c_char) -> c_int {
    // SAFETY: `environ()` returns the valid process environment pointer.
    handle_exec(fspy_nostd_alloc::pooled_bump(), false, path, argv, unsafe { environ() })
}

intercept!(execvp(64): unsafe extern "C" fn(
    prog: *const c_char,
    argv: *const *const c_char,
) -> c_int);
unsafe extern "C" fn execvp(prog: *const c_char, argv: *const *const c_char) -> c_int {
    // SAFETY: `environ()` returns the valid process environment pointer.
    handle_exec(fspy_nostd_alloc::pooled_bump(), true, prog, argv, unsafe { environ() })
}
