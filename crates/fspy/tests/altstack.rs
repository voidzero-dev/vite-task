//! The kernel writes the tracker's `SIGSYS` frames to the trapping thread's
//! alternate signal stack. A thread may unmap that stack while it is still
//! registered, as Wasmtime does when a thread exits, and the frames must not
//! land there. A thread without one must not get frames on a stack too small
//! for them.
#![cfg(target_os = "linux")]

mod test_utils;

use std::{
    ffi::{CString, c_void},
    fs::File,
    mem::MaybeUninit,
    ptr::{null, null_mut},
    sync::atomic::{AtomicI32, AtomicPtr, AtomicUsize, Ordering},
};

use fspy::PathAccess;
use linux_raw_sys::general::SS_AUTODISARM;
use test_log::test;
use test_utils::assert_contains;

fn map_stack(size: usize) -> *mut c_void {
    // SAFETY: a fresh anonymous mapping aliases nothing.
    let stack = unsafe {
        libc::mmap(
            null_mut(),
            size,
            libc::PROT_READ | libc::PROT_WRITE,
            libc::MAP_PRIVATE | libc::MAP_ANONYMOUS,
            -1,
            0,
        )
    };
    assert_ne!(stack, libc::MAP_FAILED);
    stack
}

#[test(tokio::test)]
async fn trap_after_unmapping_alternate_stack() -> anyhow::Result<()> {
    let tmp_dir = tempfile::tempdir()?;
    let tmp_path = tmp_dir.path().join("hello");
    let tmp_path_str = tmp_path.to_str().unwrap().to_owned();
    let accesses = track_fn!(tmp_path_str, |tmp_path_str: String| {
        let size = 256 << 10;
        let stack = map_stack(size);
        // SAFETY: the stack is a fresh mapping, and `old` is written before
        // it is read.
        unsafe {
            let new = libc::stack_t { ss_sp: stack, ss_flags: 0, ss_size: size };
            assert_eq!(libc::sigaltstack(&raw const new, null_mut()), 0);
            let mut old = MaybeUninit::<libc::stack_t>::uninit();
            assert_eq!(libc::sigaltstack(null(), old.as_mut_ptr()), 0);
            assert_eq!(old.assume_init().ss_sp, stack);
            assert_eq!(libc::munmap(stack, size), 0);
        }
        let _ = File::open(tmp_path_str);
    })
    .await?;
    assert_contains(&accesses, &tmp_path, PathAccess::Read);
    Ok(())
}

/// The kernel accepts any size past the minimum, even one no mapping can
/// have. A range that large also spans the tracker's own stacks, which the
/// kernel then counts as on it.
#[test(tokio::test)]
async fn trap_after_registering_huge_alternate_stack() -> anyhow::Result<()> {
    let tmp_dir = tempfile::tempdir()?;
    let tmp_path = tmp_dir.path().join("hello");
    let tmp_path_str = tmp_path.to_str().unwrap().to_owned();
    let accesses = track_fn!(tmp_path_str, |tmp_path_str: String| {
        let new =
            libc::stack_t { ss_sp: map_stack(64 << 10), ss_flags: 0, ss_size: usize::MAX - 47 };
        // SAFETY: `new` is a `stack_t`.
        assert_eq!(unsafe { libc::sigaltstack(&raw const new, null_mut()) }, 0);
        let _ = File::open(tmp_path_str);
    })
    .await?;
    assert_contains(&accesses, &tmp_path, PathAccess::Read);
    Ok(())
}

static HANDLER_PATH: AtomicPtr<libc::c_char> = AtomicPtr::new(null_mut());

extern "C" fn register_and_open(_: libc::c_int) {
    let size = 64 << 10;
    let new = libc::stack_t {
        ss_sp: map_stack(size),
        ss_flags: SS_AUTODISARM.cast_signed(),
        ss_size: size,
    };
    // SAFETY: `new` is a `stack_t`, and the path is a C string.
    unsafe {
        assert_eq!(libc::sigaltstack(&raw const new, null_mut()), 0);
        let fd = libc::openat(libc::AT_FDCWD, HANDLER_PATH.load(Ordering::Relaxed), libc::O_RDONLY);
        if fd >= 0 {
            libc::close(fd);
        }
    }
}

/// A handler on an `SS_AUTODISARM` stack runs with the stack disabled, so it
/// may register another one. Its next trap must not land on the stack it
/// runs on.
#[test(tokio::test)]
async fn register_from_handler_on_autodisarm_stack() -> anyhow::Result<()> {
    let tmp_dir = tempfile::tempdir()?;
    let tmp_path = tmp_dir.path().join("hello");
    let tmp_path_str = tmp_path.to_str().unwrap().to_owned();
    let accesses = track_fn!(tmp_path_str, |tmp_path_str: String| {
        HANDLER_PATH.store(CString::new(tmp_path_str).unwrap().into_raw(), Ordering::Relaxed);
        let size = 64 << 10;
        let stack = libc::stack_t {
            ss_sp: map_stack(size),
            ss_flags: SS_AUTODISARM.cast_signed(),
            ss_size: size,
        };
        // SAFETY: an all-zero `sigaction` is valid, `stack` is a `stack_t`,
        // and the handler has the signature `sa_handler` needs.
        unsafe {
            assert_eq!(libc::sigaltstack(&raw const stack, null_mut()), 0);
            let mut action: libc::sigaction = core::mem::zeroed();
            action.sa_sigaction = register_and_open as *const () as usize;
            action.sa_flags = libc::SA_ONSTACK;
            assert_eq!(libc::sigaction(libc::SIGUSR1, &raw const action, null_mut()), 0);
            assert_eq!(libc::raise(libc::SIGUSR1), 0);
        }
    })
    .await?;
    assert_contains(&accesses, &tmp_path, PathAccess::Read);
    Ok(())
}

static INNER_RETURNS: AtomicUsize = AtomicUsize::new(0);

fn set_autodisarm_stack(stack: *mut c_void) {
    let new = libc::stack_t {
        ss_sp: stack,
        ss_flags: SS_AUTODISARM.cast_signed(),
        ss_size: AUTODISARM_STACK_SIZE,
    };
    // SAFETY: `new` is a `stack_t`.
    assert_eq!(unsafe { libc::sigaltstack(&raw const new, null_mut()) }, 0);
}

const AUTODISARM_STACK_SIZE: usize = 256 << 10;

extern "C" fn set_stack_and_raise(_: libc::c_int) {
    set_autodisarm_stack(map_stack(AUTODISARM_STACK_SIZE));
    // SAFETY: raising a handled signal.
    assert_eq!(unsafe { libc::raise(libc::SIGUSR2) }, 0);
}

extern "C" fn trap_and_raise(_: libc::c_int) {
    // SAFETY: raising a handled signal, which blocks signals with a trapped
    // syscall first.
    assert_eq!(unsafe { libc::raise(libc::SIGWINCH) }, 0);
    // A frame over the outer handler's can make it return anywhere, such as
    // here again, which would loop.
    if INNER_RETURNS.fetch_add(1, Ordering::Relaxed) != 0 {
        // SAFETY: `abort` takes no arguments.
        unsafe { libc::abort() };
    }
}

/// A handler on an `SS_AUTODISARM` stack may register another such stack and
/// raise a signal, whose handler then runs on that one. While the inner
/// handler runs, the outer handler's frame lies on the first stack, so no
/// trap may register it again.
#[test(tokio::test)]
async fn trap_in_nested_handlers_on_autodisarm_stacks() -> anyhow::Result<()> {
    track_fn!((), |(): ()| {
        set_autodisarm_stack(map_stack(AUTODISARM_STACK_SIZE));
        let handlers: [(libc::c_int, extern "C" fn(libc::c_int)); 3] = [
            (libc::SIGUSR1, set_stack_and_raise),
            (libc::SIGUSR2, trap_and_raise),
            (libc::SIGWINCH, ignore_signal),
        ];
        // SAFETY: an all-zero `sigaction` is valid, and each handler has the
        // signature `sa_handler` needs.
        unsafe {
            for (signal, handler) in handlers {
                let mut action: libc::sigaction = core::mem::zeroed();
                action.sa_sigaction = handler as *const () as usize;
                action.sa_flags = libc::SA_ONSTACK;
                assert_eq!(libc::sigaction(signal, &raw const action, null_mut()), 0);
            }
            assert_eq!(libc::raise(libc::SIGUSR1), 0);
        }
        assert_eq!(INNER_RETURNS.load(Ordering::Relaxed), 1);
    })
    .await?;
    Ok(())
}

/// A thread that never set an alternate stack reads back none, as untracked.
/// The tracked function runs on the initial thread before the Rust runtime,
/// which would set one, and exec leaves the initial thread's stack without
/// the `SS_DISABLE` flag.
#[test(tokio::test)]
async fn query_without_alternate_stack() -> anyhow::Result<()> {
    track_fn!((), |(): ()| {
        let mut old = MaybeUninit::<libc::stack_t>::uninit();
        // SAFETY: `old` is writable for a `stack_t`, which the call writes.
        let old = unsafe {
            assert_eq!(libc::sigaltstack(null(), old.as_mut_ptr()), 0);
            old.assume_init()
        };
        assert_ne!(old.ss_flags & libc::SS_DISABLE, 0, "flags {:#x}", old.ss_flags);
    })
    .await?;
    Ok(())
}

static HANDLER_STACK_FLAGS: AtomicI32 = AtomicI32::new(0);

extern "C" fn query_stack(_: libc::c_int) {
    let mut old = MaybeUninit::<libc::stack_t>::uninit();
    // SAFETY: `old` is writable for a `stack_t`, which the call writes.
    let old = unsafe {
        assert_eq!(libc::sigaltstack(null(), old.as_mut_ptr()), 0);
        old.assume_init()
    };
    HANDLER_STACK_FLAGS.store(old.ss_flags, Ordering::Relaxed);
}

/// An `SA_ONSTACK` handler in a thread without an alternate stack runs off
/// one, as untracked, after the thread has blocked every signal and
/// unblocked them again.
#[test(tokio::test)]
async fn onstack_handler_without_alternate_stack() -> anyhow::Result<()> {
    track_fn!((), |(): ()| {
        let mut all = MaybeUninit::<libc::sigset_t>::uninit();
        let mut old = MaybeUninit::<libc::sigset_t>::uninit();
        // SAFETY: `all` is filled and `old` written before either is read,
        // an all-zero `sigaction` is valid, and the handler has the
        // signature `sa_handler` needs.
        unsafe {
            assert_eq!(libc::sigfillset(all.as_mut_ptr()), 0);
            assert_eq!(libc::pthread_sigmask(libc::SIG_BLOCK, all.as_ptr(), old.as_mut_ptr()), 0);
            assert_eq!(libc::pthread_sigmask(libc::SIG_SETMASK, old.as_ptr(), null_mut()), 0);
            let mut action: libc::sigaction = core::mem::zeroed();
            action.sa_sigaction = query_stack as *const () as usize;
            action.sa_flags = libc::SA_ONSTACK;
            assert_eq!(libc::sigaction(libc::SIGUSR1, &raw const action, null_mut()), 0);
            assert_eq!(libc::raise(libc::SIGUSR1), 0);
        }
        let flags = HANDLER_STACK_FLAGS.load(Ordering::Relaxed);
        assert_eq!(
            flags & (libc::SS_DISABLE | libc::SS_ONSTACK),
            libc::SS_DISABLE,
            "flags {flags:#x}"
        );
    })
    .await?;
    Ok(())
}

/// Spawns `sh -c 'exit 7'` the way `popen` does, with file actions and no
/// attributes, and stores its wait status at `status`, a `c_int`.
extern "C" fn spawn_like_popen(status: *mut c_void) -> *mut c_void {
    let argv = [c"sh".as_ptr(), c"-c".as_ptr(), c"exit 7".as_ptr(), null()];
    let envp = [null::<libc::c_char>()];
    // SAFETY: the file actions are initialized before use and destroyed
    // after, `argv` and `envp` are NULL-terminated arrays of C strings, and
    // the caller passes a valid `c_int` as `status`.
    unsafe {
        let mut actions = MaybeUninit::<libc::posix_spawn_file_actions_t>::uninit();
        assert_eq!(libc::posix_spawn_file_actions_init(actions.as_mut_ptr()), 0);
        let mut pid = 0;
        assert_eq!(
            libc::posix_spawn(
                &raw mut pid,
                c"/bin/sh".as_ptr(),
                actions.as_ptr(),
                null(),
                argv.as_ptr().cast(),
                envp.as_ptr().cast(),
            ),
            0
        );
        assert_eq!(libc::posix_spawn_file_actions_destroy(actions.as_mut_ptr()), 0);
        assert_eq!(libc::waitpid(pid, status.cast(), 0), pid);
    }
    null_mut()
}

const extern "C" fn ignore_signal(_: libc::c_int) {}

/// musl's `posix_spawn` runs the child on a few KiB of the parent's stack,
/// less than an `AArch64` signal frame, with the parent's alternate stack.
/// The spawning thread here has none: `pthread_create`, unlike
/// `std::thread`, sets none. The child resets handled signals, its deepest
/// trap, so the test handles one.
#[test(tokio::test)]
async fn spawn_from_thread_without_alternate_stack() -> anyhow::Result<()> {
    track_fn!((), |(): ()| {
        let mut thread = MaybeUninit::<libc::pthread_t>::uninit();
        let mut status: libc::c_int = 0;
        // SAFETY: an all-zero `sigaction` is valid, the handler has the
        // signature `sa_handler` needs, and the thread is joined before
        // `status` goes away.
        unsafe {
            let mut action: libc::sigaction = core::mem::zeroed();
            action.sa_sigaction = ignore_signal as *const () as usize;
            assert_eq!(libc::sigaction(libc::SIGUSR1, &raw const action, null_mut()), 0);
            assert_eq!(
                libc::pthread_create(
                    thread.as_mut_ptr(),
                    null(),
                    spawn_like_popen,
                    (&raw mut status).cast(),
                ),
                0
            );
            assert_eq!(libc::pthread_join(thread.assume_init(), null_mut()), 0);
        }
        assert!(libc::WIFEXITED(status), "the child did not exit: status {status:#x}");
        assert_eq!(libc::WEXITSTATUS(status), 7);
    })
    .await?;
    Ok(())
}
