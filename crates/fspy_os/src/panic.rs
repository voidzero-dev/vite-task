use core::{
    fmt::Write as _,
    panic::PanicInfo,
    sync::atomic::{AtomicBool, Ordering},
};

/// Defines the panic handler of a Linux executable or a macOS shared library
/// that doesn't use `std`.
///
/// Invoke it once, as `fspy_os::panic_handler!()`, unless the executable
/// uses `fspy_os::main!`, which already does.
///
/// A panic prints its message to stderr and ends the process, without running
/// destructors: with status 101 on Linux, and by calling `abort` on macOS.
/// Errors from printing are ignored. A panic while another one is being printed
/// ends the process at once. All of this is async-signal-safe.
///
/// Stderr (descriptor 2) must stay open and must not be replaced. If the
/// process has a seccomp filter, it must allow `write` and `exit_group`.
#[macro_export]
macro_rules! panic_handler {
    () => {
        const _: () = {
            #[panic_handler]
            fn panic(info: &::core::panic::PanicInfo<'_>) -> ! {
                $crate::__panic_handler(info)
            }
        };
    };
}

/// The body of the handler that `panic_handler!` defines.
pub fn handle(info: &PanicInfo<'_>) -> ! {
    static PANICKING: AtomicBool = AtomicBool::new(false);
    // This only elects the first printer; there is no shared payload to order.
    if !PANICKING.swap(true, Ordering::Relaxed) {
        // SAFETY: the program keeps stderr open until termination, as
        // required by panic_handler!'s contract.
        let mut stderr = unsafe { crate::stdio::stderr() };
        let _ = writeln!(stderr, "{info}");
    }
    end_process()
}

#[cfg(target_os = "macos")]
fn end_process() -> ! {
    // SAFETY: has no preconditions.
    unsafe { libc::abort() }
}

#[cfg(any(target_os = "linux", target_os = "none"))]
fn end_process() -> ! {
    loop {
        // SAFETY: terminates the process without accessing userspace memory.
        let _ = unsafe { syscalls::syscall!(syscalls::Sysno::exit_group, 101) };
    }
}
