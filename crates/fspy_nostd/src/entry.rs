/// Defines the entry point (`_start`) of a Linux executable that doesn't use
/// libc or `std`.
///
/// Invoke it once, as `fspy_nostd::main!(run)`. `run` is called with the
/// arguments and environment, and must not return:
///
/// ```text
/// #![no_std]
/// #![no_main]
///
/// fspy_nostd::main!(run);
///
/// fn run(stack: fspy_nostd::env::InitialStack<'_>) -> ! {
///     // ...
/// }
/// ```
///
/// The executable must use `#![no_main]` and can't link `std`. This also
/// invokes [`panic_handler!`](crate::panic_handler), so there can't be another
/// panic handler, and stderr must stay open.
///
/// Supports x86-64 and `AArch64`. libc and thread-local storage are not
/// initialized. Relocations are not applied, so link the executable at a fixed
/// address.
///
/// `run` can't require `InitialStack<'static>`:
///
/// ```compile_fail,E0308
/// fn run(_: fspy_nostd::env::InitialStack<'static>) -> ! {
///     loop {}
/// }
/// const _: for<'a> fn(fspy_nostd::env::InitialStack<'a>) -> ! = run;
/// ```
#[macro_export]
macro_rules! main {
    ($run:path $(,)?) => {
        $crate::panic_handler!();

        const _: () = {
            unsafe extern "C" fn __fspy_entry(sp: *const usize) -> ! {
                let run: for<'a> fn($crate::env::InitialStack<'a>) -> ! = $run;
                // SAFETY: `_start` passes the untouched Linux entry stack.
                // The callback borrows it immutably; unsafe code that replaces
                // its storage must preserve the validity of these borrows.
                let stack = unsafe { $crate::env::InitialStack::from_ptr(sp) };
                run(stack)
            }

            #[cfg(target_arch = "aarch64")]
            #[unsafe(naked)]
            #[unsafe(no_mangle)]
            unsafe extern "C" fn _start() -> ! {
                // Capture SP before any stack frame is created. BL keeps its
                // alignment and puts the return address in the link register.
                ::core::arch::naked_asm!("mov x0, sp", "bl {entry}", "brk #0", entry = sym __fspy_entry)
            }

            #[cfg(target_arch = "x86_64")]
            #[unsafe(naked)]
            #[unsafe(no_mangle)]
            unsafe extern "C" fn _start() -> ! {
                // Linux enters with RSP aligned to 16 bytes. CALL pushes the
                // return address, giving the bridge normal C entry alignment.
                ::core::arch::naked_asm!("mov rdi, rsp", "call {entry}", "ud2", entry = sym __fspy_entry)
            }

            #[cfg(not(any(target_arch = "aarch64", target_arch = "x86_64")))]
            compile_error!("fspy_nostd::main! supports only AArch64 and x86-64");
        };
    };
}
