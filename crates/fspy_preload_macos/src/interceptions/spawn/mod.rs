mod exec;
mod file_actions;
mod posix_spawn;

/// The caller's `PATH`, which `execvp`, `execlp`, `execvpe` and
/// `posix_spawnp` search.
///
/// Doesn't call `getenv`, which takes the lock that `setenv` holds while it
/// changes the environment: in a signal handler that interrupted `setenv`, the
/// thread would wait for itself, which libc ends by aborting.
fn caller_path() -> Option<&'static [u8]> {
    // SAFETY: the value is only used during the intercepted call. POSIX doesn't
    // let a program change the environment on another thread meanwhile, and
    // the exec functions read `environ` without a lock to pass it on.
    unsafe { fspy_os::env::envs() }
        .find_map(|(name, value)| if **name == *b"PATH" { value } else { None })
        .map(|value| value.count().as_units())
}
