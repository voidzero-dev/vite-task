#![cfg_attr(target_os = "none", no_std)]
#![cfg_attr(target_os = "none", no_main)]

#[cfg(not(target_os = "none"))]
const fn main() {}

#[cfg(target_os = "none")]
mod freestanding {
    use core::mem::MaybeUninit;

    use fspy_elf_loader::sigsys::{Syscall, SyscallAction, SyscallInterceptor};
    use fspy_nostd::{
        CStr, CWD,
        fs::{Mode, OFlags, getcwd, openat, readlinkat},
    };
    use syscalls::Sysno;

    fspy_nostd::main!(run);
    fspy_nostd::no_global_alloc!();

    /// `getegid` returns this under `--test-interceptor`.
    const SENTINEL: isize = 0x5eed;
    /// The size of the buffer that `getuid` reads a path into.
    const PATH_BUFFER: usize = 16;

    #[cfg(target_arch = "x86_64")]
    const TRAPPED: &[Sysno] = &[
        Sysno::getegid,
        Sysno::getgid,
        Sysno::getuid,
        Sysno::access,
        Sysno::faccessat,
        Sysno::faccessat2,
    ];
    #[cfg(target_arch = "aarch64")]
    const TRAPPED: &[Sysno] =
        &[Sysno::getegid, Sysno::getgid, Sysno::getuid, Sysno::faccessat, Sysno::faccessat2];

    /// Returns [`SENTINEL`] from `getegid`, the result of a `getppid` of its
    /// own from `getgid`, and the length of a path it reads from `getuid`,
    /// and replays the access checks.
    static TEST_INTERCEPTOR: SyscallInterceptor =
        SyscallInterceptor { syscalls: TRAPPED, handle: handle_test_syscall, observe: |_| {} };

    fn handle_test_syscall(call: &Syscall) -> SyscallAction {
        match call.sysno {
            Sysno::getegid => SyscallAction::Return(SENTINEL),
            // SAFETY: `getppid` takes no arguments.
            Sysno::getgid => SyscallAction::Return(
                unsafe { syscalls::raw::syscall0(Sysno::getppid as usize) }.cast_signed(),
            ),
            Sysno::getuid => SyscallAction::Return(read_path(call.args[0])),
            _ => SyscallAction::Replay,
        }
    }

    /// Reads the target of `/`, or the working directory when `which` is 1,
    /// into [`PATH_BUFFER`] bytes of `x`, and returns the length read or
    /// `-errno`.
    fn read_path(which: usize) -> isize {
        let mut buf = [MaybeUninit::new(b'x'); PATH_BUFFER];
        let length = if which == 1 {
            getcwd(&mut buf).map(|path| path.len_with_nul())
        } else {
            readlinkat(CWD, CStr::from(c"/"), &mut buf).map(<[u8]>::len)
        };
        length.map_or_else(|error| (-error.raw_os_error()).try_into().unwrap(), usize::cast_signed)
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
            fspy_elf_loader::exec_elf(file, path, args, stack.envs().iter().copied(), stack.auxv())
        }
    }
}
