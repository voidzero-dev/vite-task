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
//!   stays installed. A `SIGSYS` this filter didn't raise, from the target's
//!   own seccomp filter or from `kill`, goes to the disposition the target
//!   set.
//! - Blocking `SIGSYS`. The kernel kills a process whose trap raises a
//!   blocked `SIGSYS`, so neither `rt_sigprocmask` nor the mask of another
//!   signal's handler blocks it.
//! - The alternate signal stack, where the kernel writes each `SIGSYS`
//!   frame. The kernel gets a stack of the runtime's own, since the target
//!   may unmap its own while it is still registered, and a thread without
//!   one gets one (see `altstack`).
//! - This process's `exe` link, such as `/proc/self/exe`, which names the
//!   launcher. `readlink` returns the target's path, and trapped syscalls
//!   that follow the link get the target's path instead. Another tracked
//!   process's `exe` link names its target the same way (see `other_exe`).

mod altstack;
mod arch;
mod filter;
mod other_exe;
mod reclaim;
mod stack;

use core::{
    cell::UnsafeCell,
    ffi::{c_int, c_void},
    mem::{MaybeUninit, transmute},
    ops::Range,
    sync::atomic::{AtomicBool, AtomicPtr, AtomicU64, AtomicUsize, Ordering},
};

use allocator_api2::alloc::Allocator;
use elf::abi::{PF_X, PT_LOAD, PT_PHDR};
use fspy_nostd::{
    BorrowedFd, CStr, CWD, OwnedFd, Result, Thin,
    env::AuxEntry,
    fs::{Mode, OFlags, openat, readlinkat},
};
use linux_raw_sys::{
    auxvec::{AT_PHDR, AT_PHNUM},
    errno::{EINVAL, EMFILE, ENFILE, ENOSYS},
    general::{
        __kernel_sighandler_t, __sigrestore_t, AT_FDCWD, AT_SYMLINK_NOFOLLOW, O_ACCMODE, O_CREAT,
        O_EXCL, O_NOFOLLOW, O_PATH, O_TRUNC, SA_ONSTACK, SA_RESETHAND, SA_RESTORER, SA_SIGINFO,
        SIG_BLOCK, SIG_SETMASK, SIG_UNBLOCK, SIGKILL, SIGSTOP, SIGSYS, SS_DISABLE, SYS_SECCOMP,
        kernel_sigaction, kernel_sigset_t, open_how, siginfo_t, stack_t,
    },
    ptrace::{SECCOMP_MODE_FILTER, SECCOMP_SET_MODE_FILTER},
};
use syscalls::Sysno;

pub use self::reclaim::Scratch;
use self::{
    arch::Ucontext,
    filter::{AUDIT_ARCH, TRAP_DATA},
    other_exe::Program,
};

/// A trapped syscall.
pub struct Syscall {
    pub sysno: Sysno,
    /// The arguments, with a path that follows this process's `exe` link
    /// replaced by the target's path.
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
    /// Issue `execve` with these arguments instead.
    Exec(Exec),
}

/// An `execve` for the handler to issue. Its pointers point into `scratch`,
/// which the handler frees once the exec fails, or once a successful exec in
/// a child sharing this memory no longer needs it.
pub struct Exec {
    pub prog: usize,
    pub argv: usize,
    pub envp: usize,
    pub scratch: Scratch,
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
    /// Runs like `handle` for a syscall that both this filter and the
    /// target's own filter trap. The target's `SIGSYS` handler then decides
    /// what the syscall does, so this only observes it.
    ///
    /// # Safety
    ///
    /// As for `handle`.
    pub observe: unsafe fn(&Syscall),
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
/// Whether the target may have a seccomp filter of its own, which can trap
/// the handler's syscalls. Set before the target's first filter is
/// installed, inherited by `fork` and passed on to exec'd launchers.
static TARGET_FILTER: AtomicBool = AtomicBool::new(false);
/// The launcher's executable range, whose syscalls the filter lets pass.
static LAUNCHER_CODE: [AtomicU64; 2] = [AtomicU64::new(0), AtomicU64::new(0)];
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

/// Signals the kernel never blocks, plus `SIGSYS`, whose traps kill the
/// process while it is blocked.
const UNBLOCKABLE: u64 = signal_bit(SIGKILL) | signal_bit(SIGSTOP) | signal_bit(SIGSYS);

/// `sa_handler` values for the default action and for ignoring a signal.
const SIG_DFL: usize = 0;
const SIG_IGN: usize = 1;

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
    let code = launcher_code(auxv);
    LAUNCHER_CODE[0].store(code.start, Ordering::Relaxed);
    LAUNCHER_CODE[1].store(code.end, Ordering::Relaxed);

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

    if !install_filter {
        return Ok(());
    }
    let trapped = [
        Sysno::rt_sigaction,
        Sysno::rt_sigprocmask,
        Sysno::sigaltstack,
        readlink_sysno(),
        Sysno::readlinkat,
    ];
    let syscalls = trapped
        .into_iter()
        .chain(interceptor.syscalls.iter().copied().filter(|sysno| !trapped.contains(sysno)));
    filter::install(&filter::build(&code, syscalls, allocator))
}

/// Whether the target may have installed a seccomp filter of its own,
/// which a launcher it execs inherits.
pub fn target_filter() -> bool {
    TARGET_FILTER.load(Ordering::Relaxed)
}

/// Records that the target's process inherited a seccomp filter of its own.
/// Call before entering the target.
pub fn set_target_filter() {
    TARGET_FILTER.store(true, Ordering::Relaxed);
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

/// A target `SIGSYS` handler for the entry stub to run, and the signal
/// mask to run it with. A zero `handler` runs nothing.
#[repr(C)]
pub struct Forward {
    handler: usize,
    mask: u64,
}

const DONE: Forward = Forward { handler: 0, mask: 0 };

/// Handles a `SIGSYS` on the handler's private stack. `private_stack` is
/// the top of the one the entry stub switched to, or 0 for none.
extern "C" fn dispatch(
    info: *const siginfo_t,
    context: *mut c_void,
    private_stack: usize,
) -> Forward {
    // SAFETY: the kernel passes a valid `ucontext_t`, which only this thread
    // accesses until the handler returns.
    let context = unsafe { &mut *context.cast::<Ucontext>() };
    let _suspended = allow_nested_sigsys(context, private_stack != 0);
    reclaim::reclaim();
    // SAFETY: the kernel passes a valid `siginfo_t`.
    let info = unsafe { &(*info).__bindgen_anon_1.__bindgen_anon_1 };
    if info.si_code != SYS_SECCOMP.cast_signed() {
        return forward(context, Origin::Signal);
    }
    // SAFETY: a `SYS_SECCOMP` signal carries `_sigsys`.
    let sigsys = unsafe { info._sifields._sigsys };
    // The handler's own syscalls trap only under the target's filter, inside
    // a handler, which already has room for the frames of nested traps.
    let handler_trap = is_launcher_code(sigsys._call_addr.expose_provenance());
    if !handler_trap {
        altstack::ensure(context);
    }
    let nr = sigsys._syscall.cast_unsigned() as usize;
    // The filter traps only native syscalls with numbers.
    let sysno = Sysno::new(nr).filter(|_| sigsys._arch == AUDIT_ARCH);
    let args = context.args();
    if info.si_errno.cast_unsigned() != TRAP_DATA {
        if handler_trap {
            return forward(context, Origin::HandlerTrap);
        }
        if let Some(sysno) = sysno {
            // SAFETY: these are the target's arguments for `sysno`.
            unsafe { observe(sysno, args, context.uc_sigmask.sig[0]) };
        }
        return forward(context, Origin::TargetTrap);
    }
    let Some(sysno) = sysno else {
        return DONE;
    };
    let sigmask = context.uc_sigmask.sig[0];
    let result = match sysno {
        // SAFETY: these are the target's `rt_sigaction` arguments.
        Sysno::rt_sigaction => unsafe { sigaction(args) },
        // SAFETY: these are the target's `rt_sigprocmask` arguments.
        Sysno::rt_sigprocmask => unsafe { sigprocmask(context, args) },
        // SAFETY: these are the target's `sigaltstack` arguments.
        Sysno::sigaltstack => unsafe { altstack::sigaltstack(context, args) },
        // SAFETY: these are the target's `readlink(path, buffer, size)`
        // arguments.
        #[cfg(target_arch = "x86_64")]
        Sysno::readlink => unsafe { read_exe_link(CWD_ARG, args[0], args[1], args[2]) }
            // SAFETY: these are the target's arguments for `sysno`.
            .unwrap_or_else(|| unsafe { intercept(sysno, nr, args, sigmask, private_stack, None) }),
        // SAFETY: these are the target's `readlinkat(dirfd, path, buffer,
        // size)` arguments.
        Sysno::readlinkat => unsafe { read_exe_link(args[0], args[1], args[2], args[3]) }
            // SAFETY: these are the target's arguments for `sysno`.
            .unwrap_or_else(|| unsafe { intercept(sysno, nr, args, sigmask, private_stack, None) }),
        Sysno::seccomp | Sysno::prctl => install_target_filter(nr, args),
        _ => {
            // SAFETY: these are the arguments the target passed for `sysno`.
            let (args, program) = unsafe { follow_exe(sysno, args) };
            // SAFETY: these are still the target's arguments, with a path
            // that `follow_exe` may have replaced by a target's path, which
            // lives in `program`.
            unsafe { intercept(sysno, nr, args, sigmask, private_stack, program) }
        }
    };
    context.set_result(result);
    DONE
}

/// `seccomp(op, flags, args)` or `prctl(PR_SET_SECCOMP, mode, filter)`.
/// Replays it after noting a filter of the target's own, which may trap the
/// handler's syscalls from then on.
fn install_target_filter(nr: usize, args: [usize; 6]) -> isize {
    let mode =
        if nr == Sysno::seccomp as usize { SECCOMP_SET_MODE_FILTER } else { SECCOMP_MODE_FILTER };
    // Both read the operation or mode as an `int`.
    #[expect(clippy::cast_possible_truncation, reason = "takes the low word")]
    let op = if nr == Sysno::seccomp as usize { args[0] } else { args[1] } as u32;
    if op == mode {
        TARGET_FILTER.store(true, Ordering::Relaxed);
    }
    // SAFETY: these are the arguments the target passed.
    unsafe {
        syscalls::raw::syscall6(nr, args[0], args[1], args[2], args[3], args[4], args[5])
            .cast_signed()
    }
}

/// Lets the handler's own syscalls trap once the target has a filter of its
/// own, which may trap them, and keeps the frames of such nested traps off
/// the alternate stack's top, where the kernel wrote this one: on the
/// private stack, the alternate stack stays disabled until the kernel
/// restores it on return, or the entry stub does before running a target
/// handler. Returns the runtime's stack it disabled, which stays suspended
/// until the guard is dropped.
fn allow_nested_sigsys(context: &Ucontext, private_stack: bool) -> Option<altstack::Suspended> {
    if !TARGET_FILTER.load(Ordering::Relaxed) {
        return None;
    }
    let suspended = if private_stack && altstack::is_enabled(&context.uc_stack) {
        let disabled = stack_t {
            ss_sp: core::ptr::null_mut(),
            ss_flags: SS_DISABLE.cast_signed(),
            ss_size: 0,
        };
        // SAFETY: `disabled` is a valid `stack_t`; the private stack is not
        // the alternate stack, so the kernel allows disabling it.
        let _ = unsafe {
            syscalls::syscall2(Sysno::sigaltstack, (&raw const disabled).expose_provenance(), 0)
        };
        altstack::suspend(&context.uc_stack)
    } else {
        None
    };
    let sigsys = kernel_sigset_t { sig: [signal_bit(SIGSYS)] };
    // SAFETY: `sigsys` is a valid kernel `sigset_t`.
    let _ = unsafe {
        syscalls::syscall4(
            Sysno::rt_sigprocmask,
            SIG_UNBLOCK as usize,
            (&raw const sigsys).expose_provenance(),
            0,
            SIGSET_SIZE,
        )
    };
    suspended
}

fn is_launcher_code(address: usize) -> bool {
    let address = address as u64;
    (LAUNCHER_CODE[0].load(Ordering::Relaxed)..LAUNCHER_CODE[1].load(Ordering::Relaxed))
        .contains(&address)
}

/// Lets the interceptor observe a syscall that the target's filter trapped
/// before this one could, when this filter traps it too.
///
/// # Safety
///
/// `args` must be the arguments the target passed for `sysno`.
unsafe fn observe(sysno: Sysno, args: [usize; 6], sigmask: u64) {
    // SAFETY: `install` stored a `'static` interceptor before the filter.
    let interceptor = unsafe { &*INTERCEPTOR.load(Ordering::Acquire) };
    if interceptor.syscalls.contains(&sysno) {
        // SAFETY: the caller passes the target's arguments for `sysno`.
        unsafe { (interceptor.observe)(&Syscall { sysno, args, sigmask }) };
    }
}

/// Where a `SIGSYS` this filter didn't raise comes from.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Origin {
    /// `kill`, `tgkill` or `sigqueue`.
    Signal,
    /// The target's filter trapped one of the target's syscalls.
    TargetTrap,
    /// The target's filter trapped one of the handler's own syscalls.
    HandlerTrap,
}

/// Delivers a `SIGSYS` this filter didn't raise to the target's virtual
/// disposition, as the kernel would: a trap kills the process unless the
/// target handles it. A trapped syscall of the handler's own fails instead,
/// since the target never issued it.
fn forward(context: &mut Ucontext, origin: Origin) -> Forward {
    let action = SIGSYS_ACTION.load();
    match action.sa_handler_kernel.map_or(SIG_DFL, |handler| handler as usize) {
        SIG_IGN if origin == Origin::Signal => DONE,
        SIG_DFL | SIG_IGN if origin == Origin::HandlerTrap => {
            context.set_result(neg_errno(ENOSYS));
            DONE
        }
        SIG_DFL | SIG_IGN => die_of_sigsys(),
        handler => {
            if action.sa_flags & u64::from(SA_RESETHAND) != 0 {
                SIGSYS_ACTION.handler.store(SIG_DFL, Ordering::Relaxed);
            }
            // The kernel would block the delivered signal too, unless
            // `SA_NODEFER`; `SIGSYS` must stay unblocked.
            let mask = (context.uc_sigmask.sig[0] | action.sa_mask.sig[0]) & !UNBLOCKABLE;
            Forward { handler, mask }
        }
    }
}

/// Terminates the process by `SIGSYS`'s default action, as the kernel does
/// for an unhandled trap.
fn die_of_sigsys() -> ! {
    let default = kernel_sigaction {
        sa_handler_kernel: None,
        sa_flags: 0,
        sa_restorer: None,
        sa_mask: kernel_sigset_t { sig: [0] },
    };
    let sigsys = kernel_sigset_t { sig: [signal_bit(SIGSYS)] };
    // SAFETY: `default` and `sigsys` are a valid kernel `sigaction` and
    // `sigset_t`, and the other calls take no pointers. With `SIGSYS`
    // unblocked, it is delivered as `tgkill` returns.
    unsafe {
        let _ = syscalls::syscall4(
            Sysno::rt_sigaction,
            SIGSYS as usize,
            (&raw const default).expose_provenance(),
            0,
            SIGSET_SIZE,
        );
        let _ = syscalls::syscall4(
            Sysno::rt_sigprocmask,
            SIG_UNBLOCK as usize,
            (&raw const sigsys).expose_provenance(),
            0,
            SIGSET_SIZE,
        );
        let pid = syscalls::syscall0(Sysno::getpid).unwrap_or(0);
        let tid = syscalls::syscall0(Sysno::gettid).unwrap_or(0);
        let _ = syscalls::syscall3(Sysno::tgkill, pid, tid, SIGSYS as usize);
    }
    unreachable!("SIGSYS's default action returned");
}

/// Handles a trapped syscall with the installed interceptor. `private_stack`
/// is the top of the private stack the handler runs on, or 0 for none.
/// `program` holds a path that `args` may point to, which lives until the
/// syscall is made.
///
/// # Safety
///
/// `args` must be the arguments the target passed for `sysno`, numbered `nr`,
/// or point into `program` instead.
unsafe fn intercept(
    sysno: Sysno,
    nr: usize,
    args: [usize; 6],
    sigmask: u64,
    private_stack: usize,
    program: Option<Program>,
) -> isize {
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
        SyscallAction::Exec(exec) => {
            // The exec's arguments live in its own scratch. A successful exec
            // never returns, which in a `vfork` child sharing its parent's
            // memory would leave `program` mapped there.
            drop(program);
            // SAFETY: the interceptor built the exec's arguments in its
            // scratch.
            unsafe { reclaim::exec(exec, private_stack) }
        }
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
    context.uc_sigmask.sig = [new & !UNBLOCKABLE];
    0
}

/// `AT_FDCWD` as a syscall argument.
const CWD_ARG: usize = AT_FDCWD.cast_unsigned() as usize;

/// Open flags under which an open keeps this process's `exe` link: opening
/// the link itself, or a write. The kernel fails a write with `ETXTBSY` for
/// a running executable such as the launcher, but not for the target, which
/// it did not exec.
const OPEN_KEEPS_LINK: u32 = O_NOFOLLOW | O_ACCMODE | O_TRUNC;

/// Whether an open with `flags` follows this process's `exe` link. Under
/// `O_PATH` the kernel drops the other flags, so only `O_NOFOLLOW` keeps the
/// link. `O_CREAT | O_EXCL` does not follow a symlink at the end of the path.
const fn open_follows(flags: usize) -> bool {
    if flags & O_PATH as usize != 0 {
        return flags & O_NOFOLLOW as usize == 0;
    }
    let exclusive = (O_CREAT | O_EXCL) as usize;
    flags & OPEN_KEEPS_LINK as usize == 0 && flags & exclusive != exclusive
}

/// Replaces the path of a syscall that follows a symlink at the end of its
/// path with a target's path, if the path names the `exe` link of this or
/// another tracked process. Calls that do not follow it, such as `lstat`,
/// keep the link. Another process's target is returned with the arguments,
/// which point into it.
///
/// # Safety
///
/// `args` must be arguments that the kernel accepts for `sysno`: its path is
/// NULL or a C string, and an `openat2` `open_how` is NULL or readable for
/// the size passed.
unsafe fn follow_exe(sysno: Sysno, mut args: [usize; 6]) -> ([usize; 6], Option<Program>) {
    let unset = |index: usize, flag: u32| args[index] & flag as usize == 0;
    let (dirfd, path) = match sysno {
        #[cfg(target_arch = "x86_64")]
        Sysno::open if open_follows(args[1]) => (CWD_ARG, 0),
        #[cfg(target_arch = "x86_64")]
        Sysno::stat | Sysno::access => (CWD_ARG, 0),
        Sysno::execve => (CWD_ARG, 0),
        Sysno::openat if open_follows(args[2]) => (args[0], 1),
        // SAFETY: the caller passes `openat2`'s `open_how` and its size.
        Sysno::openat2 if unsafe { open_how_follows(args[2], args[3]) } => (args[0], 1),
        Sysno::faccessat => (args[0], 1),
        Sysno::statx if unset(2, AT_SYMLINK_NOFOLLOW) => (args[0], 1),
        #[cfg(target_arch = "x86_64")]
        Sysno::newfstatat if unset(3, AT_SYMLINK_NOFOLLOW) => (args[0], 1),
        #[cfg(target_arch = "aarch64")]
        Sysno::fstatat if unset(3, AT_SYMLINK_NOFOLLOW) => (args[0], 1),
        Sysno::faccessat2 if unset(3, AT_SYMLINK_NOFOLLOW) => (args[0], 1),
        Sysno::execveat if unset(4, AT_SYMLINK_NOFOLLOW) => (args[0], 1),
        _ => return (args, None),
    };
    // SAFETY: the caller passes the path argument as NULL or a C string.
    match unsafe { exe_link(dirfd, args[path]) } {
        Some(ExeLink::Own) => {
            // SAFETY: `install` wrote the NUL-terminated path before the
            // filter.
            args[path] = unsafe { (*EXE_PATH.0.get()).as_ptr() }.expose_provenance();
            (args, None)
        }
        Some(ExeLink::Other(dir)) => {
            let mut program = other_exe::program(dir.as_fd());
            if let Some(program) = &mut program {
                args[path] = program.path_arg();
            }
            (args, program)
        }
        None => (args, None),
    }
}

/// Whether `openat2` with the `open_how` at `how`, of `size` bytes, follows
/// this process's `exe` link. The kernel follows no `/proc` magic link under
/// a `RESOLVE_*` flag, so the call is replayed as it is.
///
/// # Safety
///
/// `how` must be NULL or readable for `size` bytes.
unsafe fn open_how_follows(how: usize, size: usize) -> bool {
    if how == 0 || size < size_of::<open_how>() {
        return false;
    }
    // SAFETY: the caller passes `how` readable for `size` bytes, which holds
    // an `open_how`.
    let how = unsafe { core::ptr::with_exposed_provenance::<open_how>(how).read_unaligned() };
    how.resolve == 0 && usize::try_from(how.flags).is_ok_and(open_follows)
}

/// Whose `exe` link a path names.
enum ExeLink {
    /// This process's.
    Own,
    /// Another process's, with that process's `/proc/<pid>` or
    /// `/proc/<pid>/task/<tid>` directory, which keeps naming it.
    Other(OwnedFd),
}

/// Whose `exe` link `path` at `dirfd` names, if any: this process's, as
/// `/proc/self/exe`, `/proc/<pid>/exe`, `/proc/thread-self/exe`, or `exe` at
/// a `/proc/self` descriptor do, or another process's. The kernel opens the
/// link itself, and the descriptor's `/proc/self/fd` entry names it under
/// `/proc/<pid>/`.
///
/// # Safety
///
/// `path` must be NULL or a C string.
unsafe fn exe_link(dirfd: usize, path: usize) -> Option<ExeLink> {
    if path == 0 {
        return None;
    }
    // SAFETY: the caller passes `path` as a C string.
    let path = unsafe { CStr::<Thin>::from_ptr(core::ptr::with_exposed_provenance(path)) };
    let name = path.count().as_units();
    if name != b"exe" && !name.ends_with(b"/exe") {
        return None;
    }
    // The kernel ignores `dirfd` for an absolute path, even an invalid one.
    let dirfd = if name.starts_with(b"/") {
        CWD
    } else {
        // The kernel reads `dirfd` as an `int`.
        #[expect(
            clippy::cast_possible_truncation,
            clippy::cast_possible_wrap,
            reason = "takes the low word"
        )]
        let dirfd = dirfd as i32;
        // SAFETY: `dirfd` is the target's descriptor argument, and the kernel
        // fails one that is not open with `EBADF`.
        unsafe { BorrowedFd::try_borrow_raw(dirfd) }?
    };
    let flags = OFlags::PATH | OFlags::NOFOLLOW | OFlags::CLOEXEC;
    let file = match openat(dirfd, path, flags, Mode::empty()) {
        Ok(file) => file,
        Err(error) => {
            // Without a descriptor to spare, the usual name still matches if
            // it is a symlink, which `readlink` checks without one.
            let exhausted = [EMFILE, ENFILE].map(u32::cast_signed).contains(&error.raw_os_error());
            return (exhausted
                && name == b"/proc/self/exe"
                && readlinkat(CWD, path, &mut [MaybeUninit::uninit()]).is_ok())
            .then_some(ExeLink::Own);
        }
    };
    let fd = file.as_raw_fd().cast_unsigned() as usize;
    // `/proc/self/fd/<fd>` and a NUL.
    let mut fd_link = *b"/proc/self/fd/\0\0\0\0\0\0\0\0\0\0\0";
    let digits = fd.checked_ilog10().unwrap_or(0) as usize + 1;
    let mut rest = fd;
    for digit in fd_link[14..14 + digits].iter_mut().rev() {
        *digit = b"0123456789"[rest % 10];
        rest /= 10;
    }
    let mut link = [MaybeUninit::uninit(); 64];
    // SAFETY: the zeroed tail NUL-terminates `fd_link`.
    let link = readlinkat(CWD, unsafe { CStr::<Thin>::from_ptr(fd_link.as_ptr()) }, &mut link);
    drop(file);
    let mut pid = [MaybeUninit::uninit(); 16];
    let pid = readlinkat(CWD, CStr::from(c"/proc/self"), &mut pid);
    let (Ok(link), Ok(pid)) = (link, pid) else {
        return None;
    };
    // `<pid>` or `<pid>/task/<tid>`.
    let dir = link.strip_prefix(b"/proc/")?.strip_suffix(b"/exe")?;
    let (process, task) =
        dir.split_at(dir.iter().position(|&unit| unit == b'/').unwrap_or(dir.len()));
    if process == pid {
        return Some(ExeLink::Own);
    }
    let is_id = |id: &[u8]| !id.is_empty() && id.iter().all(u8::is_ascii_digit);
    if !is_id(process) || !(task.is_empty() || task.strip_prefix(b"/task/").is_some_and(is_id)) {
        return None;
    }
    // `/proc/<dir>` and a NUL; `link` is shorter than the buffer.
    let mut dir_path = [0; 64];
    dir_path[..6].copy_from_slice(b"/proc/");
    dir_path[6..6 + dir.len()].copy_from_slice(dir);
    // SAFETY: the zeroed tail NUL-terminates `dir_path`.
    let dir_path = unsafe { CStr::<Thin>::from_ptr(dir_path.as_ptr()) };
    let flags = OFlags::PATH | OFlags::CLOEXEC;
    openat(CWD, dir_path, flags, Mode::empty()).ok().map(ExeLink::Other)
}

/// Writes the target's path to `readlink`'s buffer for an `exe` link of this
/// or another tracked process, or returns `None` for any other path.
///
/// # Safety
///
/// `path` must be NULL or a C string, and `buffer` writable for `size`
/// bytes.
unsafe fn read_exe_link(dirfd: usize, path: usize, buffer: usize, size: usize) -> Option<isize> {
    // SAFETY: the caller passes `path` as NULL or a C string.
    let program = match unsafe { exe_link(dirfd, path) }? {
        // SAFETY: the caller passes `buffer` writable for `size` bytes.
        ExeLink::Own => return Some(unsafe { read_exe_path(buffer, size) }),
        ExeLink::Other(dir) => other_exe::program(dir.as_fd())?,
    };
    if size.cast_signed() <= 0 {
        return Some(neg_errno(EINVAL));
    }
    let path = program.as_bytes();
    let len = path.len().min(size);
    // SAFETY: the caller passes `buffer` writable for `size` bytes.
    unsafe {
        core::ptr::copy_nonoverlapping(
            path.as_ptr(),
            core::ptr::with_exposed_provenance_mut(buffer),
            len,
        );
    }
    Some(len.cast_signed())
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
