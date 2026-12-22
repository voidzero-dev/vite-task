#![cfg_attr(target_os = "none", no_std)]
#![cfg_attr(target_os = "none", no_main)]

#[cfg(target_os = "none")]
extern crate alloc;

#[cfg(not(target_os = "none"))]
const fn main() {}

#[cfg(target_os = "none")]
mod exec;
#[cfg(target_os = "none")]
mod report;

#[cfg(target_os = "none")]
mod launcher {
    use alloc::vec::Vec;
    use core::{cell::UnsafeCell, iter::once, ptr::with_exposed_provenance};

    use fspy_elf_loader::sigsys::{self, Syscall, SyscallAction, SyscallInterceptor};
    use fspy_nostd::{
        CStr, CWD, Fat, OwnedFd, Thin,
        env::InitialStack,
        fs::{Mode, OFlags, openat},
    };
    use fspy_nostd_alloc::{PageBump, page_bump, to_vec_in};
    use fspy_shared::ipc::{AccessChannelConf, AccessSender, IpcStr, TrackingLoss};
    use fspy_shared_unix::{
        linux::{ExecName, Launch, LaunchMode},
        probe::{PROBE_REPLY, is_probe_call},
    };
    use linux_raw_sys::{
        auxvec::AT_EXECFN,
        general::{AT_FDCWD, SIG_SETMASK, SIGSYS, kernel_sigset_t},
    };
    use syscalls::Sysno;

    use crate::{
        exec,
        report::{self, arg_i32, arg_u32},
    };

    fspy_nostd::main!(run);
    fspy_nostd::no_global_alloc!();

    struct SyncCell<T>(UnsafeCell<T>);

    // SAFETY: `run` writes both cells once, single-threaded, before the filter
    // traps anything; afterwards they are only read.
    unsafe impl<T> Sync for SyncCell<T> {}

    /// What the `SIGSYS` handler needs from startup.
    pub struct Runtime {
        /// This launcher's access channel, passed on to nested launchers.
        pub channel: AccessChannelConf<'static>,
        /// The path this launcher was exec'd by, which nested execs reuse.
        pub launcher: &'static [u8],
        /// `None` when the channel is already closed.
        pub sender: Option<AccessSender>,
    }

    static STARTUP_BUMP: SyncCell<PageBump> = SyncCell(UnsafeCell::new(page_bump()));
    static RUNTIME: SyncCell<Option<Runtime>> = SyncCell(UnsafeCell::new(None));

    pub fn runtime() -> &'static Runtime {
        // SAFETY: `run` sets `RUNTIME` before the filter traps anything.
        unsafe { (*RUNTIME.0.get()).as_ref() }.unwrap()
    }

    #[cfg(target_arch = "x86_64")]
    const TRACKED_SYSCALLS: &[Sysno] = &[
        Sysno::open,
        Sysno::openat,
        Sysno::openat2,
        Sysno::creat,
        Sysno::getdents,
        Sysno::getdents64,
        Sysno::stat,
        Sysno::lstat,
        Sysno::newfstatat,
        Sysno::statx,
        Sysno::access,
        Sysno::faccessat,
        Sysno::faccessat2,
        Sysno::mkdir,
        Sysno::mkdirat,
        Sysno::rename,
        Sysno::renameat,
        Sysno::renameat2,
        Sysno::link,
        Sysno::linkat,
        Sysno::symlink,
        Sysno::symlinkat,
        Sysno::execve,
        Sysno::execveat,
    ];

    #[cfg(target_arch = "aarch64")]
    const TRACKED_SYSCALLS: &[Sysno] = &[
        Sysno::openat,
        Sysno::openat2,
        Sysno::getdents64,
        Sysno::fstatat,
        Sysno::statx,
        Sysno::faccessat,
        Sysno::faccessat2,
        Sysno::mkdirat,
        Sysno::renameat,
        Sysno::renameat2,
        Sysno::linkat,
        Sysno::symlinkat,
        Sysno::execve,
        Sysno::execveat,
    ];

    static INTERCEPTOR: SyscallInterceptor =
        SyscallInterceptor { syscalls: TRACKED_SYSCALLS, handle, observe };

    /// Reports a syscall the traced program's own seccomp filter traps and
    /// handles, such as a sandbox's brokered `open`.
    ///
    /// # Safety
    ///
    /// `call` must hold the arguments the traced program passed for its
    /// syscall.
    unsafe fn observe(call: &Syscall) {
        // SAFETY: these are the traced program's arguments for the syscall.
        unsafe { report::syscall(call.sysno, call.args) };
    }

    /// Reports a trapped syscall's access, or runs an exec through the
    /// nested launcher.
    ///
    /// # Safety
    ///
    /// `call` must hold the arguments the traced program passed for its
    /// syscall.
    unsafe fn handle(call: &Syscall) -> SyscallAction {
        let args = call.args;
        match call.sysno {
            // SAFETY: these are the traced program's `execve` arguments.
            Sysno::execve => unsafe {
                exec::handle(AT_FDCWD, args[0], args[1], args[2], 0, call.sigmask)
            },
            Sysno::execveat => {
                let flags = arg_u32(args[4]);
                // SAFETY: these are the traced program's `execveat` arguments.
                unsafe {
                    exec::handle(arg_i32(args[0]), args[1], args[2], args[3], flags, call.sigmask)
                }
            }
            Sysno::faccessat | Sysno::faccessat2
                if is_probe_call(
                    arg_i32(args[0]),
                    arg_i32(args[2]),
                    if call.sysno == Sysno::faccessat2 { arg_i32(args[3]) } else { 0 },
                ) =>
            {
                SyscallAction::Return(PROBE_REPLY as isize)
            }
            sysno => {
                // SAFETY: these are the traced program's arguments for `sysno`.
                unsafe { report::syscall(sysno, args) };
                SyscallAction::Replay
            }
        }
    }

    /// Returns what the kernel's exec would have made `AT_EXECFN` and the
    /// process name (`comm`) for `exec_name`. `exe_path` is the program's
    /// resolved path.
    fn exec_names(
        exec_name: ExecName<'static>,
        exe_path: &[u8],
        bump: &'static PageBump,
    ) -> (CStr<'static, Thin>, CStr<'static, Thin>) {
        let last_component = |path: &[u8]| -> usize {
            path.iter().rposition(|&unit| unit == b'/').map_or(0, |slash| slash + 1)
        };
        match exec_name {
            ExecName::Path(path) => {
                let units = path.count().as_units_with_nul();
                let comm = CStr::<Fat>::from_units_with_nul(&units[last_component(units)..])
                    .expect("a C string's tail is a C string")
                    .as_thin();
                (path, comm)
            }
            ExecName::EmptyPath { fd } => {
                let mut digits = itoa::Buffer::new();
                let execfn = exec::concat_c_str(bump, &[b"/dev/fd/", digits.format(fd).as_bytes()]);
                (execfn, exec::concat_c_str(bump, &[&exe_path[last_component(exe_path)..]]))
            }
        }
    }

    #[expect(clippy::needless_pass_by_value, reason = "signature required by main!")]
    fn run(stack: InitialStack<'_>) -> ! {
        // SAFETY: only this single-threaded startup uses the bump.
        let bump: &'static PageBump = unsafe { &*STARTUP_BUMP.0.get() };
        let mut launch = None;
        let mut envs = Vec::with_capacity_in(stack.envs().len(), bump);
        for &env in stack.envs() {
            // The decoded launch lives in `bump`, not on the initial stack,
            // which the program may overwrite.
            match Launch::from_env_entry(env.count().as_units(), bump) {
                Some(found) => launch = Some(found),
                None => envs.push(env),
            }
        }
        let Some(Ok(Launch { mode, channel, program, exec_name })) = launch else {
            panic!("usage: FSPY_LAUNCH=<launch> fspy_preload_linux ARGV0 [ARGS...]");
        };
        let args = stack.args();

        let execfn = stack
            .auxv()
            .iter()
            .find(|entry| entry.key == usize::try_from(AT_EXECFN).unwrap())
            .expect("missing AT_EXECFN")
            .value;
        // SAFETY: the kernel points `AT_EXECFN` at a C string on the initial
        // stack, which is intact during startup.
        let launcher = unsafe { CStr::<Thin>::from_ptr(with_exposed_provenance(execfn)) };
        let launcher = to_vec_in(launcher.count().as_units(), bump).leak();
        let sender = channel.sender(bump);
        // SAFETY: single-threaded, before the filter traps anything.
        unsafe { *RUNTIME.0.get() = Some(Runtime { channel, launcher, sender }) };

        let file = match mode {
            LaunchMode::Root => {
                openat(CWD, program, OFlags::RDONLY | OFlags::CLOEXEC, Mode::empty())
                    .expect("cannot open the program")
            }
            LaunchMode::Nested { program_fd, .. } => {
                let program_fd = i32::try_from(program_fd).expect("invalid program descriptor");
                // SAFETY: the process that exec'd this launcher left it the
                // program's file open at `program_fd` for this launcher alone.
                unsafe { OwnedFd::from_raw_fd(program_fd) }
            }
        };
        // `/proc/self/exe` names the program by its resolved path.
        let exe_path = report::fd_path(bump, file.as_raw_fd()).expect("cannot resolve the program");
        if let LaunchMode::Nested { target_filter: true, .. } = mode {
            sigsys::set_target_filter();
        }
        // SAFETY: this fresh single-threaded launcher has not entered the
        // target, and the kernel's auxv describes it.
        let installed = unsafe {
            sigsys::install(
                stack.auxv(),
                &exe_path,
                &INTERCEPTOR,
                mode == LaunchMode::Root,
                page_bump(),
            )
        };
        if let Err(error) = installed {
            // Run untracked, and say so, so the run is not cached.
            if let Some(sender) = &runtime().sender {
                sender.report_loss(&TrackingLoss::SeccompInstallFailed {
                    program: IpcStr::from_bytes(program.count().as_units()),
                    errno: error.raw_os_error(),
                });
            }
            // The program runs from its path; it doesn't inherit the file.
            drop(file);
            let mut env_pointers = Vec::with_capacity_in(envs.len() + 1, bump);
            env_pointers
                .extend(envs.iter().map(|env| env.as_ptr().expose_provenance()).chain(once(0)));
            // SAFETY: `program` is a C string, `args` is the kernel's
            // NULL-terminated array of C strings, and `env_pointers` is a
            // NULL-terminated array of the kernel's environment strings.
            let error = unsafe {
                syscalls::syscall3(
                    Sysno::execve,
                    program.as_ptr().expose_provenance(),
                    args.as_ptr().expose_provenance(),
                    env_pointers.as_ptr().expose_provenance(),
                )
            };
            panic!("cannot exec the program untracked: {error:?}");
        }
        let (execfn, comm) = exec_names(exec_name, &exe_path, bump);
        // The kernel named the process after the launcher; name it as the
        // program's exec would have. Under a filter that traps `prctl`, the
        // installed handler fails the call instead of the trap killing the
        // process.
        let _ = fspy_nostd::thread::set_name(comm);
        if let LaunchMode::Nested { sigmask, .. } = mode {
            // `SIGSYS` stays unblocked: a trap with it blocked kills the thread.
            let sigmask = kernel_sigset_t { sig: [sigmask & !(1 << (SIGSYS - 1))] };
            // SAFETY: `sigmask` is a valid kernel `sigset_t`.
            unsafe {
                syscalls::syscall!(
                    Sysno::rt_sigprocmask,
                    SIG_SETMASK,
                    &raw const sigmask,
                    0,
                    size_of::<kernel_sigset_t>()
                )
            }
            .expect("cannot restore the signal mask");
        }
        // SAFETY: the launcher is fresh and single-threaded, and the kernel's
        // auxv describes it.
        unsafe {
            fspy_elf_loader::exec_elf(
                file,
                bump,
                execfn,
                args.iter().copied(),
                envs.iter().copied(),
                stack.auxv(),
            )
        }
    }
}
