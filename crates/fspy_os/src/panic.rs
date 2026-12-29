#[cfg(windows)]
use core::ptr::null_mut;
use core::{
    fmt::Write as _,
    panic::PanicInfo,
    sync::atomic::{AtomicBool, Ordering},
};

#[cfg(windows)]
use windows_sys::Win32::{
    Storage::FileSystem::WriteFile,
    System::{
        Console::{GetStdHandle, STD_ERROR_HANDLE},
        SystemServices::FAST_FAIL_FATAL_APP_EXIT,
    },
};

/// Defines the panic handler of a Linux executable, or of a macOS or Windows
/// shared library, that doesn't use `std`.
///
/// Invoke it once, as `fspy_os::panic_handler!()`, unless the executable
/// uses `fspy_os::main!`, which already does.
///
/// A panic prints its message to stderr and ends the process, without running
/// destructors: with status 101 on Linux, by calling `abort` on macOS, and with
/// a fast fail on Windows, as `std` does when it aborts, which ends it with
/// status `0xC0000409`. Errors from printing are ignored. A panic while another
/// one is being printed ends the process at once. All of this is
/// async-signal-safe on Linux and macOS, and works in `DllMain` on Windows.
///
/// On Linux and macOS, stderr (descriptor 2) must stay open and must not be
/// replaced. If the process has a seccomp filter, it must allow `write` and
/// `exit_group`.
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
        #[cfg(not(windows))]
        // SAFETY: the program keeps stderr open until termination, as
        // required by panic_handler!'s contract.
        let mut stderr = unsafe { crate::stdio::stderr() };
        #[cfg(windows)]
        let mut stderr = Stderr::get();
        let _ = writeln!(stderr, "{info}");
    }
    end_process()
}

/// The process's standard error, which is `NULL` or invalid if it has none.
/// Writing to it fails then.
#[cfg(windows)]
struct Stderr(crate::RawHandle);

#[cfg(windows)]
impl Stderr {
    fn get() -> Self {
        // SAFETY: only reads the handle from the process parameters.
        Self(unsafe { GetStdHandle(STD_ERROR_HANDLE) })
    }
}

#[cfg(windows)]
impl core::fmt::Write for Stderr {
    fn write_str(&mut self, text: &str) -> core::fmt::Result {
        let mut bytes = text.as_bytes();
        while !bytes.is_empty() {
            let len = u32::try_from(bytes.len()).unwrap_or(u32::MAX);
            let mut written = 0;
            // SAFETY: `bytes` is readable for `len` bytes and `written` is
            // writable. Windows rejects a handle that isn't valid.
            let result =
                unsafe { WriteFile(self.0, bytes.as_ptr(), len, &raw mut written, null_mut()) };
            if result == 0 || written == 0 {
                return Err(core::fmt::Error);
            }
            bytes = bytes.get(written as usize..).ok_or(core::fmt::Error)?;
        }
        Ok(())
    }
}

/// What `__fastfail` in the Windows SDK compiles to.
#[cfg(windows)]
fn end_process() -> ! {
    // SAFETY: ends the process without returning or unwinding.
    unsafe {
        #[cfg(any(target_arch = "x86", target_arch = "x86_64"))]
        core::arch::asm!("int 0x29", in("ecx") FAST_FAIL_FATAL_APP_EXIT, options(noreturn, nostack));
        #[cfg(target_arch = "aarch64")]
        core::arch::asm!("brk 0xf003", in("w0") FAST_FAIL_FATAL_APP_EXIT, options(noreturn, nostack));
    }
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
