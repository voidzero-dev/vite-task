#![cfg_attr(target_os = "none", no_std)]
#![cfg_attr(target_os = "none", no_main)]

#[cfg(not(target_os = "none"))]
const fn main() {}

#[cfg(target_os = "none")]
mod freestanding {
    use fspy_elf_loader::sigsys::{Syscall, SyscallAction, SyscallInterceptor};
    use fspy_nostd::{
        CWD,
        fs::{Mode, OFlags, openat},
    };
    use syscalls::Sysno;

    fspy_nostd::main!(run);
    fspy_nostd::no_global_alloc!();

    /// `getegid` returns this under `--test-interceptor`.
    const SENTINEL: isize = 0x5eed;

    #[cfg(target_arch = "x86_64")]
    const TRAPPED: &[Sysno] =
        &[Sysno::getegid, Sysno::getgid, Sysno::access, Sysno::faccessat, Sysno::faccessat2];
    #[cfg(target_arch = "aarch64")]
    const TRAPPED: &[Sysno] = &[Sysno::getegid, Sysno::getgid, Sysno::faccessat, Sysno::faccessat2];

    /// Returns [`SENTINEL`] from `getegid`, the result of a `getppid` of its
    /// own from `getgid`, and replays the access checks.
    static TEST_INTERCEPTOR: SyscallInterceptor =
        SyscallInterceptor { syscalls: TRAPPED, handle: handle_test_syscall, observe: |_| {} };

    fn handle_test_syscall(call: &Syscall) -> SyscallAction {
        match call.sysno {
            Sysno::getegid => SyscallAction::Return(SENTINEL),
            // SAFETY: `getppid` takes no arguments.
            Sysno::getgid => SyscallAction::Return(
                unsafe { syscalls::raw::syscall0(Sysno::getppid as usize) }.cast_signed(),
            ),
            _ => SyscallAction::Replay,
        }
    }

    // The kernel enters with argc, argv, envp, and auxv on the initial stack.
    // Consume those views before exec_elf replaces the stack.
    #[expect(clippy::needless_pass_by_value, reason = "signature required by main!")]
    fn run(stack: fspy_nostd::env::InitialStack<'_>) -> ! {
        // Invocation: launcher [--test-interceptor] ELF_PATH TARGET_ARGV0
        // [TARGET_ARGS...]. The kernel supplied this stack for the launcher;
        // exec_elf will build another one for the target, with the launcher's
        // own arguments removed.
        let mut args = stack.args().iter().copied();
        let _launcher = args.next().expect("missing launcher argv[0]");
        let mut path = args.next().expect("missing target path");
        let intercept = path.count().as_units() == b"--test-interceptor";
        if intercept {
            path = args.next().expect("missing target path");
        }
        let file = openat(CWD, path, OFlags::RDONLY | OFlags::CLOEXEC, Mode::empty())
            .expect("cannot open target");
        if intercept {
            // SAFETY: this fresh single-threaded process has not entered the
            // target, and the kernel's auxv describes the launcher.
            unsafe {
                fspy_elf_loader::sigsys::install(
                    stack.auxv(),
                    path.count().as_units(),
                    &TEST_INTERCEPTOR,
                    true,
                    fspy_nostd_alloc::page_bump(),
                )
            }
            .expect("cannot install the seccomp filter");
        }
        // SAFETY: this is a fresh single-threaded freestanding process. The
        // parent selects a trusted fixture and kernel auxv references stay
        // valid until copied. There is no runtime requiring stack cleanup.
        unsafe {
            fspy_elf_loader::exec_elf(
                file,
                &fspy_nostd_alloc::page_bump(),
                path,
                args,
                stack.envs().iter().copied(),
                stack.auxv(),
            )
        }
    }
}
