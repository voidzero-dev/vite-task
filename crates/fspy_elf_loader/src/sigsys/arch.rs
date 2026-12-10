//! Kernel signal-frame layouts and entry stubs for x86-64 and `AArch64`.

#[cfg(target_arch = "x86_64")]
mod imp {
    use core::arch::naked_asm;

    use linux_raw_sys::general::{kernel_sigset_t, stack_t};
    use syscalls::Sysno;

    const REG_R8: usize = 0;
    const REG_R9: usize = 1;
    const REG_R10: usize = 2;
    const REG_RDI: usize = 8;
    const REG_RSI: usize = 9;
    const REG_RDX: usize = 12;
    const REG_RAX: usize = 13;

    #[repr(C)]
    struct Mcontext {
        gregs: [u64; 23],
        fpregs: usize,
        reserved: [u64; 8],
    }

    #[expect(clippy::struct_field_names, reason = "matches the Linux UAPI field names")]
    #[repr(C)]
    pub struct Ucontext {
        uc_flags: u64,
        uc_link: usize,
        uc_stack: stack_t,
        uc_mcontext: Mcontext,
        pub uc_sigmask: kernel_sigset_t,
    }

    const _: () = assert!(core::mem::offset_of!(Ucontext, uc_mcontext) == 40);
    const _: () = assert!(core::mem::offset_of!(Ucontext, uc_sigmask) == 296);

    impl Ucontext {
        /// The trapped syscall's arguments, which syscall entry leaves in
        /// their registers.
        #[expect(clippy::cast_possible_truncation, reason = "64-bit registers")]
        pub const fn args(&self) -> [usize; 6] {
            let regs = &self.uc_mcontext.gregs;
            let args = [REG_RDI, REG_RSI, REG_RDX, REG_R10, REG_R8, REG_R9];
            let mut values = [0; 6];
            let mut index = 0;
            while index < 6 {
                values[index] = regs[args[index]] as usize;
                index += 1;
            }
            values
        }

        /// Sets the value the trapped syscall returns once the handler
        /// returns.
        pub const fn set_result(&mut self, result: isize) {
            self.uc_mcontext.gregs[REG_RAX] = result.cast_unsigned() as u64;
        }
    }

    /// `SA_RESTORER` target: the handler returns here to restore the
    /// interrupted context. It never returns.
    #[unsafe(naked)]
    pub unsafe extern "C" fn restorer() {
        naked_asm!("mov rax, {nr}", "syscall", "ud2", nr = const Sysno::rt_sigreturn as usize);
    }

    /// The `SIGSYS` handler. It switches to a private stack, because the
    /// trapping code may run on a tiny one (musl's `posix_spawn` child has
    /// about 5 KiB), calls `dispatch`, and switches back.
    #[unsafe(naked)]
    pub unsafe extern "C" fn handler() {
        // Entry: RDI = signo, RSI = siginfo, RDX = ucontext, RSP % 16 == 8.
        naked_asm!(
            "push rbx",
            "push r12",
            "push r13",
            "push r14",
            "sub rsp, 8",
            "mov rbx, rsi",
            "mov r12, rdx",
            "call {acquire}",
            "mov r14, rax",
            "mov r13, rsp",
            "test rax, rax",
            "jz 2f",
            "mov rsp, rax",
            "2:",
            "mov rdi, rbx",
            "mov rsi, r12",
            "call {dispatch}",
            "mov rsp, r13",
            "test r14, r14",
            "jz 3f",
            "mov rdi, r14",
            "call {release}",
            "3:",
            "add rsp, 8",
            "pop r14",
            "pop r13",
            "pop r12",
            "pop rbx",
            "ret",
            acquire = sym crate::sigsys::stack::acquire,
            dispatch = sym crate::sigsys::dispatch,
            release = sym crate::sigsys::stack::release,
        );
    }
}

#[cfg(target_arch = "aarch64")]
mod imp {
    use core::arch::naked_asm;

    use linux_raw_sys::general::{kernel_sigset_t, stack_t};
    use syscalls::Sysno;

    #[repr(C, align(16))]
    struct Sigcontext {
        fault_address: u64,
        regs: [u64; 31],
        sp: u64,
        pc: u64,
        pstate: u64,
    }

    #[repr(C)]
    pub struct Ucontext {
        uc_flags: u64,
        uc_link: usize,
        uc_stack: stack_t,
        pub uc_sigmask: kernel_sigset_t,
        /// The kernel pads `uc_sigmask` to 128 bytes.
        sigmask_padding: [u8; 120],
        uc_mcontext: Sigcontext,
    }

    const _: () = assert!(core::mem::offset_of!(Ucontext, uc_sigmask) == 40);
    const _: () = assert!(core::mem::offset_of!(Ucontext, uc_mcontext) == 176);

    impl Ucontext {
        /// The trapped syscall's arguments (X0-X5). X0 is also the return
        /// register, which seccomp only documents as holding an
        /// architecture-dependent value. The kernel restores the first
        /// argument there before raising `SIGSYS`, and Chromium's sandbox
        /// relies on it too.
        #[expect(clippy::cast_possible_truncation, reason = "64-bit registers")]
        pub const fn args(&self) -> [usize; 6] {
            let regs = &self.uc_mcontext.regs;
            let mut values = [0; 6];
            let mut index = 0;
            while index < 6 {
                values[index] = regs[index] as usize;
                index += 1;
            }
            values
        }

        /// Sets the value the trapped syscall returns once the handler
        /// returns.
        pub const fn set_result(&mut self, result: isize) {
            self.uc_mcontext.regs[0] = result.cast_unsigned() as u64;
        }
    }

    /// `SA_RESTORER` target: the handler returns here to restore the
    /// interrupted context. It never returns.
    #[unsafe(naked)]
    pub unsafe extern "C" fn restorer() {
        naked_asm!("mov x8, #{nr}", "svc #0", "brk #0", nr = const Sysno::rt_sigreturn as usize);
    }

    /// The `SIGSYS` handler. It switches to a private stack, because the
    /// trapping code may run on a tiny one (musl's `posix_spawn` child has
    /// about 5 KiB), calls `dispatch`, and switches back.
    #[unsafe(naked)]
    pub unsafe extern "C" fn handler() {
        // Entry: X0 = signo, X1 = siginfo, X2 = ucontext, X30 = restorer.
        naked_asm!(
            "stp x29, x30, [sp, #-48]!",
            "mov x29, sp",
            "stp x19, x20, [sp, #16]",
            "stp x21, x22, [sp, #32]",
            "mov x19, x1",
            "mov x20, x2",
            "bl {acquire}",
            "mov x21, x0",
            "mov x22, sp",
            "cbz x0, 2f",
            "mov sp, x0",
            "2:",
            "mov x0, x19",
            "mov x1, x20",
            "bl {dispatch}",
            "mov sp, x22",
            "cbz x21, 3f",
            "mov x0, x21",
            "bl {release}",
            "3:",
            "ldp x21, x22, [sp, #32]",
            "ldp x19, x20, [sp, #16]",
            "ldp x29, x30, [sp], #48",
            "ret",
            acquire = sym crate::sigsys::stack::acquire,
            dispatch = sym crate::sigsys::dispatch,
            release = sym crate::sigsys::stack::release,
        );
    }
}

pub use imp::{Ucontext, handler, restorer};
