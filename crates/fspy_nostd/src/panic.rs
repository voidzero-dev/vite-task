use core::{
    fmt::Write as _,
    panic::PanicInfo,
    sync::atomic::{AtomicBool, Ordering},
};

/// Defines the panic handler of a Linux executable that doesn't use `std`.
///
/// Invoke it once, as `fspy_nostd::panic_handler!()`, unless the executable
/// uses [`main!`](crate::main), which already does.
///
/// A panic prints its message to stderr and ends the process with status 101,
/// without running destructors. Errors from printing are ignored. A panic
/// while another one is being printed ends the process at once.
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
        // SAFETY: the executable keeps stderr open until termination, as
        // required by panic_handler!'s contract.
        let mut stderr = unsafe { crate::stdio::stderr() };
        let _ = writeln!(stderr, "{info}");
    }
    loop {
        // SAFETY: terminates the process without accessing userspace memory.
        let _ = unsafe { syscalls::syscall!(syscalls::Sysno::exit_group, 101) };
    }
}
