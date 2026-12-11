//! Run a loaded target with its syscalls trapped into an interceptor.
//!
//! [`install`] installs a `SIGSYS` handler and a seccomp filter that traps
//! the interceptor's syscalls when the target issues them. The handler runs
//! the interceptor, then either replays the syscall or returns its result.
//! The launcher's own code, which includes the handler, is exempt.
//!
//! Loading the target in-process leaves state that would expose or break the
//! runtime, so the handler also virtualizes it:
//!
//! - The `SIGSYS` disposition. The target sees the one it set, while ours
//!   stays installed.
//! - Blocking `SIGSYS`. The kernel kills a process whose trap raises a
//!   blocked `SIGSYS`, so neither `rt_sigprocmask` nor the mask of another
//!   signal's handler blocks it.
//! - `readlink` of `/proc/self/exe`, which names the target instead of the
//!   launcher.

mod arch;
mod filter;
mod stack;

use core::{
    cell::UnsafeCell,
    ffi::{c_int, c_void},
    mem::transmute,
    ops::Range,
    sync::atomic::{AtomicPtr, AtomicU64, AtomicUsize, Ordering},
};

use allocator_api2::alloc::Allocator;
use elf::abi::{PF_X, PT_LOAD, PT_PHDR};
use fspy_nostd::{CStr, Result, Thin, env::AuxEntry};
use linux_raw_sys::{
    auxvec::{AT_PHDR, AT_PHNUM},
    errno::EINVAL,
    general::{
        __kernel_sighandler_t, __sigrestore_t, SA_ONSTACK, SA_RESTORER, SA_SIGINFO, SIG_BLOCK,
        SIG_SETMASK, SIG_UNBLOCK, SIGKILL, SIGSTOP, SIGSYS, SYS_SECCOMP, kernel_sigaction,
        kernel_sigset_t, siginfo_t,
    },
};
use syscalls::Sysno;

use self::{arch::Ucontext, filter::AUDIT_ARCH};

/// A trapped syscall.
pub struct Syscall {
    pub sysno: Sysno,
    pub args: [usize; 6],
    /// The calling thread's signal mask, which the handler's own mask
    /// replaces until it returns.
    pub sigmask: u64,
}

/// What the handler does with a trapped syscall.
pub enum SyscallAction {
    /// Issue the syscall unchanged.
    Replay,
    /// Return this value (a result, or a negated `errno`) without issuing it.
    Return(isize),
}

/// Syscalls to trap and the function that handles them.
pub struct SyscallInterceptor {
    pub syscalls: &'static [Sysno],
    /// Runs on the trapping thread, in a signal handler, possibly in a
    /// `vfork` child sharing its parent's memory.
    ///
    /// # Safety
    ///
    /// The handler calls it with the arguments the target passed for the
    /// syscall, so it may access the memory they point at as the syscall
    /// would.
    pub handle: unsafe fn(&Syscall) -> SyscallAction,
}

struct SyncCell<T>(UnsafeCell<T>);

// SAFETY: written once by `install` before the filter can trap anything; the
// handler only reads it afterwards.
unsafe impl<T> Sync for SyncCell<T> {}

/// The target's virtual `SIGSYS` disposition. `rt_sigaction` calls that race
/// may mix the fields of two updates, which the target can only read back.
struct VirtualSigaction {
    handler: AtomicUsize,
    flags: AtomicU64,
    restorer: AtomicUsize,
    mask: AtomicU64,
}

impl VirtualSigaction {
    fn load(&self) -> kernel_sigaction {
        // SAFETY: an `Option` of a function pointer is a nullable pointer.
        // These hold the target's values, which are only handed back to it.
        unsafe {
            kernel_sigaction {
                sa_handler_kernel: transmute::<usize, __kernel_sighandler_t>(
                    self.handler.load(Ordering::Relaxed),
                ),
                sa_flags: self.flags.load(Ordering::Relaxed),
                sa_restorer: transmute::<usize, __sigrestore_t>(
                    self.restorer.load(Ordering::Relaxed),
                ),
                sa_mask: kernel_sigset_t { sig: [self.mask.load(Ordering::Relaxed)] },
            }
        }
    }

    fn store(&self, action: &kernel_sigaction) {
        let handler = action.sa_handler_kernel.map_or(0, |handler| handler as usize);
        let restorer = action.sa_restorer.map_or(0, |restorer| restorer as usize);
        self.handler.store(handler, Ordering::Relaxed);
        self.flags.store(action.sa_flags, Ordering::Relaxed);
        self.restorer.store(restorer, Ordering::Relaxed);
        self.mask.store(action.sa_mask.sig[0], Ordering::Relaxed);
    }
}

static INTERCEPTOR: AtomicPtr<SyscallInterceptor> = AtomicPtr::new(core::ptr::null_mut());
static EXE_PATH: SyncCell<[u8; fspy_nostd::fs::PATH_MAX]> =
    SyncCell(UnsafeCell::new([0; fspy_nostd::fs::PATH_MAX]));
static EXE_PATH_LEN: AtomicUsize = AtomicUsize::new(0);
static SIGSYS_ACTION: VirtualSigaction = VirtualSigaction {
    handler: AtomicUsize::new(0),
    flags: AtomicU64::new(0),
    restorer: AtomicUsize::new(0),
    mask: AtomicU64::new(0),
};

/// The `sigsetsize` that `rt_sigaction` and `rt_sigprocmask` take.
const SIGSET_SIZE: usize = size_of::<kernel_sigset_t>();

const fn signal_bit(signal: u32) -> u64 {
    1 << (signal - 1)
}

/// Installs the handler, and the filter when `install_filter` is true, for a target
/// whose executable is `exe_path`. The filter is built in `allocator`, which
/// may be freed once this returns.
///
/// A process exec'd from a trapped syscall inherits the filter of the
/// process that trapped, so it installs only the handler: a second filter
/// would trap the same syscalls.
///
/// # Errors
///
/// Returns the error from installing the filter. The handler is installed
/// either way, but nothing traps without the filter.
///
/// # Panics
///
/// Panics if `auxv` lacks the launcher's program headers or `exe_path` is
/// not shorter than `PATH_MAX`.
///
/// # Safety
///
/// Call once, in a fresh single-threaded launcher, before entering the
/// target. `auxv` must describe the launcher.
pub unsafe fn install<A: Allocator>(
    auxv: &[AuxEntry],
    exe_path: &[u8],
    interceptor: &'static SyscallInterceptor,
    install_filter: bool,
    allocator: A,
) -> Result<()> {
    assert!(exe_path.len() < fspy_nostd::fs::PATH_MAX, "the executable path is too long");
    // SAFETY: single-threaded, and the handler is not installed yet.
    let exe = unsafe { &mut *EXE_PATH.0.get() };
    exe[..exe_path.len()].copy_from_slice(exe_path);
    EXE_PATH_LEN.store(exe_path.len(), Ordering::Relaxed);
    INTERCEPTOR.store(core::ptr::from_ref(interceptor).cast_mut(), Ordering::Release);

    let action = kernel_sigaction {
        // SAFETY: with `SA_SIGINFO`, the kernel calls the handler with the
        // `siginfo_t` and `ucontext_t` that it expects.
        sa_handler_kernel: Some(unsafe {
            transmute::<unsafe extern "C" fn(), unsafe extern "C" fn(c_int)>(arch::handler)
        }),
        // SA_ONSTACK: the kernel's signal frame must not land on stacks too
        // small for it, such as Go's goroutine stacks.
        sa_flags: (SA_SIGINFO | SA_RESTORER | SA_ONSTACK).into(),
        sa_restorer: Some(arch::restorer),
        // Other signals wait until the handler returns. The handler leaves
        // the alternate stack for a private one, so the kernel would put
        // their frames at the alternate stack's top, over the SIGSYS frame.
        sa_mask: kernel_sigset_t { sig: [!signal_bit(SIGSYS)] },
    };
    // SAFETY: `action` is a valid kernel `sigaction`.
    unsafe { syscalls::syscall!(Sysno::rt_sigaction, SIGSYS, &raw const action, 0, SIGSET_SIZE) }
        .expect("cannot install the SIGSYS handler");
    let sigsys = kernel_sigset_t { sig: [signal_bit(SIGSYS)] };
    // SAFETY: `sigsys` is a valid kernel `sigset_t`.
    unsafe {
        syscalls::syscall!(Sysno::rt_sigprocmask, SIG_UNBLOCK, &raw const sigsys, 0, SIGSET_SIZE)
    }
    .expect("cannot unblock SIGSYS");
    stack::install_altstack();

    if !install_filter {
        return Ok(());
    }
    let trapped = [Sysno::rt_sigaction, Sysno::rt_sigprocmask, readlink_sysno(), Sysno::readlinkat];
    let syscalls = trapped
        .into_iter()
        .chain(interceptor.syscalls.iter().copied().filter(|sysno| !trapped.contains(sysno)));
    filter::install(&filter::build(&launcher_code(auxv), syscalls, allocator))
}

/// The absolute path of the target executable, which `/proc/self/exe` names.
pub fn exe_path() -> CStr<'static, Thin> {
    // SAFETY: `install` wrote the path, and `PATH_MAX` leaves room for a NUL
    // that `EXE_PATH` was zero-initialized with.
    unsafe { CStr::from_ptr((*EXE_PATH.0.get()).as_ptr()) }
}

#[cfg(target_arch = "x86_64")]
const fn readlink_sysno() -> Sysno {
    Sysno::readlink
}

// AArch64 has only `readlinkat`; trapping it twice is harmless.
#[cfg(target_arch = "aarch64")]
const fn readlink_sysno() -> Sysno {
    Sysno::readlinkat
}

/// The launcher's executable range, from the program headers the kernel
/// mapped.
fn launcher_code(auxv: &[AuxEntry]) -> Range<u64> {
    let value = |key| {
        auxv.iter()
            .find(|entry| entry.key == usize::try_from(key).unwrap())
            .expect("missing launcher program headers")
            .value
    };
    let phdr = value(AT_PHDR);
    // SAFETY: the kernel maps the launcher's program headers at `AT_PHDR`.
    let headers = unsafe {
        core::slice::from_raw_parts(
            core::ptr::with_exposed_provenance::<elf::segment::Elf64_Phdr>(phdr),
            value(AT_PHNUM),
        )
    };
    let bias = headers
        .iter()
        .find(|header| header.p_type == PT_PHDR)
        .map_or(0, |header| phdr as u64 - header.p_vaddr);
    let code = headers
        .iter()
        .find(|header| header.p_type == PT_LOAD && header.p_flags & PF_X != 0)
        .expect("the launcher has no executable segment");
    let start = bias + code.p_vaddr;
    start..start + code.p_memsz
}

/// Handles a `SIGSYS` on the handler's private stack.
extern "C" fn dispatch(info: *const siginfo_t, context: *mut c_void) {
    // SAFETY: the kernel passes a valid `siginfo_t`.
    let info = unsafe { &(*info).__bindgen_anon_1.__bindgen_anon_1 };
    if info.si_code != SYS_SECCOMP.cast_signed() {
        return;
    }
    // SAFETY: a `SYS_SECCOMP` signal carries `_sigsys`.
    let sigsys = unsafe { info._sifields._sigsys };
    let nr = sigsys._syscall.cast_unsigned() as usize;
    // The filter traps only native syscalls with numbers.
    let Some(sysno) = Sysno::new(nr).filter(|_| sigsys._arch == AUDIT_ARCH) else {
        return;
    };
    // SAFETY: the kernel passes a valid `ucontext_t`, which only this thread
    // accesses until the handler returns.
    let context = unsafe { &mut *context.cast::<Ucontext>() };
    let args = context.args();
    let result = match sysno {
        // SAFETY: these are the target's `rt_sigaction` arguments.
        Sysno::rt_sigaction => unsafe { sigaction(args) },
        // SAFETY: these are the target's `rt_sigprocmask` arguments.
        Sysno::rt_sigprocmask => unsafe { sigprocmask(context, args) },
        // SAFETY: the target passed `args[0]` to `readlink` as its path.
        #[cfg(target_arch = "x86_64")]
        Sysno::readlink if unsafe { is_proc_self_exe(args[0]) } => {
            // SAFETY: the target passed `args[1]` to `readlink` as a buffer
            // of `args[2]` bytes.
            unsafe { read_exe_path(args[1], args[2]) }
        }
        // SAFETY: the target passed `args[1]` to `readlinkat` as its path.
        Sysno::readlinkat if unsafe { is_proc_self_exe(args[1]) } => {
            // SAFETY: the target passed `args[2]` to `readlinkat` as a buffer
            // of `args[3]` bytes.
            unsafe { read_exe_path(args[2], args[3]) }
        }
        // SAFETY: these are the arguments the target passed for `sysno`.
        _ => unsafe { intercept(sysno, nr, args, context.uc_sigmask.sig[0]) },
    };
    context.set_result(result);
}

/// Handles a trapped syscall with the installed interceptor.
///
/// # Safety
///
/// `args` must be the arguments the target passed for `sysno`, numbered `nr`.
unsafe fn intercept(sysno: Sysno, nr: usize, args: [usize; 6], sigmask: u64) -> isize {
    // SAFETY: `install` stored a `'static` interceptor before the filter.
    let interceptor = unsafe { &*INTERCEPTOR.load(Ordering::Acquire) };
    let action = if interceptor.syscalls.contains(&sysno) {
        // SAFETY: the caller passes the target's arguments for `sysno`.
        unsafe { (interceptor.handle)(&Syscall { sysno, args, sigmask }) }
    } else {
        SyscallAction::Replay
    };
    match action {
        // SAFETY: these are the arguments the target passed.
        SyscallAction::Replay => unsafe {
            syscalls::raw::syscall6(nr, args[0], args[1], args[2], args[3], args[4], args[5])
                .cast_signed()
        },
        SyscallAction::Return(result) => result,
    }
}

const fn neg_errno(errno: u32) -> isize {
    -(errno.cast_signed() as isize)
}

/// `rt_sigaction(signal, act, oldact, sigsetsize)`. `SIGSYS` uses the
/// virtual disposition; other signals' handlers are installed with `SIGSYS`
/// left out of their masks.
///
/// # Safety
///
/// `act` must be NULL or a readable kernel `sigaction`, and `oldact` NULL or
/// a writable one.
unsafe fn sigaction(args: [usize; 6]) -> isize {
    if args[3] != SIGSET_SIZE {
        return neg_errno(EINVAL);
    }
    // The kernel reads `signal` as an `int`.
    #[expect(clippy::cast_possible_truncation, reason = "takes the low word")]
    let signal = args[0] as u32;
    if signal != SIGSYS {
        // SAFETY: the caller passes `act` as NULL or a readable kernel
        // `sigaction`.
        return unsafe { install_sigaction(args) };
    }
    let old = SIGSYS_ACTION.load();
    if args[1] != 0 {
        // SAFETY: the caller passes `act` as a readable kernel `sigaction`.
        let new = unsafe { core::ptr::with_exposed_provenance::<kernel_sigaction>(args[1]).read() };
        SIGSYS_ACTION.store(&new);
    }
    if args[2] != 0 {
        // SAFETY: the caller passes `oldact` as a writable kernel `sigaction`.
        unsafe { core::ptr::with_exposed_provenance_mut::<kernel_sigaction>(args[2]).write(old) };
    }
    0
}

/// Issues `rt_sigaction` for a signal other than `SIGSYS`, with `SIGSYS`
/// removed from the handler's mask. `oldact` then reads back without it.
///
/// # Safety
///
/// `act` must be NULL or a readable kernel `sigaction`.
unsafe fn install_sigaction(args: [usize; 6]) -> isize {
    let action = (args[1] != 0).then(|| {
        // SAFETY: the caller passes `act` as a readable kernel `sigaction`.
        let mut action =
            unsafe { core::ptr::with_exposed_provenance::<kernel_sigaction>(args[1]).read() };
        action.sa_mask.sig[0] &= !signal_bit(SIGSYS);
        action
    });
    let act = action.as_ref().map_or(0, |action| core::ptr::from_ref(action).expose_provenance());
    // SAFETY: `act` is NULL or points at `action`, which outlives the call,
    // and the rest are the target's arguments.
    unsafe {
        syscalls::raw::syscall4(Sysno::rt_sigaction as usize, args[0], act, args[2], args[3])
            .cast_signed()
    }
}

/// `rt_sigprocmask(how, set, oldset, sigsetsize)`, applied to the mask the
/// kernel restores when the handler returns, with `SIGSYS` left unblocked.
///
/// # Safety
///
/// `set` must be NULL or a readable kernel `sigset_t`, and `oldset` NULL or
/// a writable one.
unsafe fn sigprocmask(context: &mut Ucontext, args: [usize; 6]) -> isize {
    if args[3] != SIGSET_SIZE {
        return neg_errno(EINVAL);
    }
    let old = context.uc_sigmask;
    let [old_bits] = old.sig;
    let new = if args[1] == 0 {
        old_bits
    } else {
        // SAFETY: the caller passes `set` as a readable kernel `sigset_t`.
        let [set] = unsafe {
            core::ptr::with_exposed_provenance::<kernel_sigset_t>(args[1]).read_unaligned()
        }
        .sig;
        match u32::try_from(args[0]) {
            Ok(SIG_BLOCK) => old_bits | set,
            Ok(SIG_UNBLOCK) => old_bits & !set,
            Ok(SIG_SETMASK) => set,
            _ => return neg_errno(EINVAL),
        }
    };
    if args[2] != 0 {
        // SAFETY: the caller passes `oldset` as a writable kernel `sigset_t`.
        unsafe {
            core::ptr::with_exposed_provenance_mut::<kernel_sigset_t>(args[2]).write_unaligned(old);
        }
    }
    context.uc_sigmask.sig =
        [new & !(signal_bit(SIGKILL) | signal_bit(SIGSTOP) | signal_bit(SIGSYS))];
    0
}

/// Whether `path` is `/proc/self/exe`.
///
/// # Safety
///
/// `path` must be NULL or a C string.
unsafe fn is_proc_self_exe(path: usize) -> bool {
    if path == 0 {
        return false;
    }
    // SAFETY: the caller passes `path` as a C string.
    let path = unsafe { core::ffi::CStr::from_ptr(core::ptr::with_exposed_provenance(path)) };
    path.to_bytes() == b"/proc/self/exe"
}

/// Writes the target's path to `readlink`'s buffer, truncated without a NUL
/// as `readlink` does.
///
/// # Safety
///
/// `buffer` must be writable for `size` bytes.
unsafe fn read_exe_path(buffer: usize, size: usize) -> isize {
    if size.cast_signed() <= 0 {
        return neg_errno(EINVAL);
    }
    let len = EXE_PATH_LEN.load(Ordering::Relaxed).min(size);
    // SAFETY: the caller passes `buffer` writable for `size` bytes, and
    // `EXE_PATH` holds at least `len` bytes.
    unsafe {
        core::ptr::copy_nonoverlapping(
            (*EXE_PATH.0.get()).as_ptr(),
            core::ptr::with_exposed_provenance_mut(buffer),
            len,
        );
    }
    len.cast_signed()
}
