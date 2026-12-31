//! Tracked calls keep working in a signal handler that interrupts other
//! tracked calls and libc's own locked sections.
//!
//! The handler searches `PATH` through `execvp`. libc's `getenv` takes the lock
//! that `setenv` holds on macOS, so a tracker that calls it aborts when the
//! signal interrupts `setenv`.
//!
//! Windows has no signals: nothing interrupts a thread to run other code on it.
#![cfg(unix)]

mod test_utils;

use std::{
    ffi::{CStr, CString},
    fs,
    io::Error,
    mem::MaybeUninit,
    ptr::{null, null_mut},
    sync::atomic::{AtomicPtr, AtomicUsize, Ordering},
};

use fspy::PathAccess;
use libc::{c_char, c_int};
use test_log::test;

use crate::test_utils::assert_contains;

/// How many signals to handle. Most of them interrupt `setenv` or a tracked
/// call, since the interrupted code does little else.
const SIGNALS: usize = 300;

static HANDLED: AtomicUsize = AtomicUsize::new(0);
/// The C string the handler passes to `stat`.
static HANDLER_PATH: AtomicPtr<c_char> = AtomicPtr::new(null_mut());

extern "C" fn handler(_signal: c_int) {
    const MISSING: &CStr = c"fspy_test_not_exist";
    let mut stat = MaybeUninit::<libc::stat>::uninit();
    let argv = [MISSING.as_ptr(), null()];
    // SAFETY: the paths are C strings, `stat` is writable, and `argv` is a
    // NULL-terminated array of C strings.
    let succeeded = unsafe {
        libc::stat(HANDLER_PATH.load(Ordering::Relaxed), stat.as_mut_ptr()) == 0
            && libc::execvp(MISSING.as_ptr(), argv.as_ptr()) == -1
            && Error::last_os_error().raw_os_error() == Some(libc::ENOENT)
    };
    if !succeeded {
        // SAFETY: `abort` has no preconditions, and a handler may call it.
        unsafe { libc::abort() };
    }
    HANDLED.fetch_add(1, Ordering::Relaxed);
}

#[test(tokio::test)]
async fn tracks_calls_that_interrupt_others() -> anyhow::Result<()> {
    let dir = tempfile::tempdir()?;
    let interrupted = dir.path().join("interrupted");
    let in_handler = dir.path().join("in_handler");
    fs::write(&interrupted, "")?;
    fs::write(&in_handler, "")?;

    let paths = (interrupted.to_str().unwrap().to_owned(), in_handler.to_str().unwrap().to_owned());
    let accesses = track_fn!(paths, |(interrupted, in_handler): (String, String)| {
        let interrupted = CString::new(interrupted).unwrap();
        HANDLER_PATH.store(CString::new(in_handler).unwrap().into_raw(), Ordering::Relaxed);

        // The first call adds the variable. Those below write the same value in
        // place, so the handler never sees the environment half-changed.
        let set_env = || {
            // SAFETY: both are C strings, and this is the only thread that uses
            // the environment.
            assert_eq!(unsafe { libc::setenv(c"FSPY_TEST".as_ptr(), c"value".as_ptr(), 1) }, 0);
        };
        set_env();

        // SAFETY: a zeroed `sigaction` is valid, and has an empty mask.
        let mut action: libc::sigaction = unsafe { std::mem::zeroed() };
        action.sa_sigaction = handler as *const () as usize;
        action.sa_flags = libc::SA_RESTART;
        // SAFETY: `action` is valid, and the handler only uses what is set up
        // above.
        unsafe { assert_eq!(libc::sigaction(libc::SIGALRM, &raw const action, null_mut()), 0) };

        for handled in 0..SIGNALS {
            // Each timer fires once, so that a slow handler can't keep this
            // loop from going on.
            let timer = libc::itimerval {
                it_interval: libc::timeval { tv_sec: 0, tv_usec: 0 },
                it_value: libc::timeval { tv_sec: 0, tv_usec: 200 },
            };
            // SAFETY: `timer` is valid.
            unsafe {
                assert_eq!(libc::setitimer(libc::ITIMER_REAL, &raw const timer, null_mut()), 0);
            }
            while HANDLED.load(Ordering::Relaxed) == handled {
                for _ in 0..100 {
                    set_env();
                }
                // SAFETY: the path is a C string, and the descriptor is open.
                unsafe {
                    let fd = libc::open(interrupted.as_ptr(), libc::O_RDONLY);
                    assert!(fd >= 0, "{}", Error::last_os_error());
                    assert_eq!(libc::close(fd), 0);
                }
            }
        }
    })
    .await?;

    assert_contains(&accesses, &interrupted, PathAccess::Read);
    assert_contains(&accesses, &in_handler, PathAccess::Read);
    Ok(())
}
