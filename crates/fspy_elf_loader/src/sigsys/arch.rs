//! Kernel signal-frame layouts and entry stubs for x86-64 and `AArch64`.

/// Offsets of the [`Forward`](super::Forward) fields the entry stubs read.
const FORWARD_HANDLER: usize = core::mem::offset_of!(super::Forward, handler);
const FORWARD_MASK: usize = core::mem::offset_of!(super::Forward, mask);
const FORWARD_STACK: usize = core::mem::offset_of!(super::Forward, stack);
// The entry stubs reserve 32 bytes for it.
const _: () = assert!(size_of::<super::Forward>() <= 32);

#[cfg(target_arch = "x86_64")]
mod imp {
    use core::arch::naked_asm;

    use linux_raw_sys::general::{
        SIG_SETMASK, SIGSYS, SS_AUTODISARM, SS_DISABLE, kernel_sigset_t, stack_t,
    };
    use syscalls::Sysno;

    const REG_R8: usize = 0;
    const REG_R9: usize = 1;
    const REG_R10: usize = 2;
    const REG_RDI: usize = 8;
    const REG_RSI: usize = 9;
    const REG_RDX: usize = 12;
    const REG_RAX: usize = 13;
    const REG_RSP: usize = 15;

    /// The bytes below the stack pointer that signal handlers must leave
    /// alone.
    pub const RED_ZONE: usize = 128;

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
        pub uc_stack: stack_t,
        uc_mcontext: Mcontext,
        pub uc_sigmask: kernel_sigset_t,
    }

    const UC_STACK: usize = 16;
    const UC_STACK_FLAGS: usize = UC_STACK + core::mem::offset_of!(stack_t, ss_flags);
    const UC_SIGMASK: usize = 296;
    const _: () = assert!(core::mem::offset_of!(Ucontext, uc_stack) == UC_STACK);
    const _: () = assert!(core::mem::offset_of!(Ucontext, uc_mcontext) == 40);
    const _: () = assert!(core::mem::offset_of!(Ucontext, uc_sigmask) == UC_SIGMASK);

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

        /// The interrupted code's stack pointer.
        #[expect(clippy::cast_possible_truncation, reason = "64-bit registers")]
        pub const fn stack_pointer(&self) -> usize {
            self.uc_mcontext.gregs[REG_RSP] as usize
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
    ///
    /// When `dispatch` returns a target handler, it runs here, after the
    /// private stack is released: on the stack `dispatch` chose, with the
    /// alternate stack the kernel saved, the mask `dispatch` computed, and
    /// the trapping thread's registers, as the kernel would run it. `SIGSYS`
    /// is left out of the mask the kernel restores on return.
    #[unsafe(naked)]
    pub unsafe extern "C" fn handler() {
        // Entry: RDI = signo, RSI = siginfo, RDX = ucontext, RSP % 16 == 8.
        naked_asm!(
            "push rbx",
            "push r12",
            "push r13",
            "push r14",
            "push r15",
            // [rsp]: the `Forward` that `dispatch` stores.
            "sub rsp, 32",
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
            "mov rdx, r14",
            "mov rcx, r13",
            "call {dispatch}",
            "mov rsp, r13",
            "test r14, r14",
            "jz 3f",
            "mov rdi, r14",
            "call {release}",
            "3:",
            "mov r15, [rsp + {forward_handler}]",
            "test r15, r15",
            "jz 5f",
            // Restore the alternate stack the kernel saved, which `dispatch`
            // disables on the private stack once the target has a filter.
            // Otherwise it is unchanged and the call fails, harmlessly, since
            // the handler runs on it. The kernel leaves an `SS_AUTODISARM`
            // one disabled while the handler runs, and `dispatch` keeps it
            // disabled for a handler it moves off it.
            "test r14, r14",
            "jz 4f",
            "cmp qword ptr [rsp + {forward_stack}], 0",
            "jne 4f",
            "test dword ptr [r12 + {uc_stack_flags}], {ss_kept_off}",
            "jnz 4f",
            "mov eax, {sys_sigaltstack}",
            "lea rdi, [r12 + {uc_stack}]",
            "xor esi, esi",
            "syscall",
            "4:",
            "mov eax, {sys_rt_sigprocmask}",
            "mov edi, {sig_setmask}",
            "lea rsi, [rsp + {forward_mask}]",
            "xor edx, edx",
            "mov r10d, 8",
            "syscall",
            "mov edi, {sigsys}",
            "mov rsi, rbx",
            "mov rdx, r12",
            "mov rax, [rsp + {forward_stack}]",
            "test rax, rax",
            "jz 6f",
            "mov rsp, rax",
            "6:",
            "call r15",
            "mov rsp, r13",
            "btr qword ptr [r12 + {uc_sigmask}], {sigsys} - 1",
            "5:",
            "add rsp, 32",
            "pop r15",
            "pop r14",
            "pop r13",
            "pop r12",
            "pop rbx",
            "ret",
            acquire = sym crate::sigsys::stack::acquire,
            dispatch = sym crate::sigsys::dispatch,
            release = sym crate::sigsys::stack::release,
            forward_handler = const super::FORWARD_HANDLER,
            forward_mask = const super::FORWARD_MASK,
            forward_stack = const super::FORWARD_STACK,
            uc_stack = const UC_STACK,
            uc_stack_flags = const UC_STACK_FLAGS,
            uc_sigmask = const UC_SIGMASK,
            ss_kept_off = const SS_DISABLE | SS_AUTODISARM,
            sys_sigaltstack = const Sysno::sigaltstack as usize,
            sys_rt_sigprocmask = const Sysno::rt_sigprocmask as usize,
            sig_setmask = const SIG_SETMASK,
            sigsys = const SIGSYS,
        );
    }
}

#[cfg(target_arch = "aarch64")]
mod imp {
    use core::arch::naked_asm;

    use linux_raw_sys::general::{
        SIG_SETMASK, SIGSYS, SS_AUTODISARM, SS_DISABLE, kernel_sigset_t, stack_t,
    };
    use syscalls::Sysno;

    /// The `AArch64` ABI has no red zone.
    pub const RED_ZONE: usize = 0;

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
        pub uc_stack: stack_t,
        pub uc_sigmask: kernel_sigset_t,
        /// The kernel pads `uc_sigmask` to 128 bytes.
        sigmask_padding: [u8; 120],
        uc_mcontext: Sigcontext,
    }

    const UC_STACK: usize = 16;
    const UC_STACK_FLAGS: usize = UC_STACK + core::mem::offset_of!(stack_t, ss_flags);
    const UC_SIGMASK: usize = 40;
    const _: () = assert!(core::mem::offset_of!(Ucontext, uc_stack) == UC_STACK);
    const _: () = assert!(core::mem::offset_of!(Ucontext, uc_sigmask) == UC_SIGMASK);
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

        /// The interrupted code's stack pointer.
        #[expect(clippy::cast_possible_truncation, reason = "64-bit registers")]
        pub const fn stack_pointer(&self) -> usize {
            self.uc_mcontext.sp as usize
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
    ///
    /// When `dispatch` returns a target handler, it runs here, after the
    /// private stack is released: on the stack `dispatch` chose, with the
    /// alternate stack the kernel saved, the mask `dispatch` computed, and
    /// the trapping thread's registers, including X28 (Go's `g`), as the
    /// kernel would run it. `SIGSYS` is left out of the mask the kernel
    /// restores on return.
    #[unsafe(naked)]
    pub unsafe extern "C" fn handler() {
        // Entry: X0 = signo, X1 = siginfo, X2 = ucontext, X30 = restorer.
        naked_asm!(
            "stp x29, x30, [sp, #-96]!",
            "mov x29, sp",
            "stp x19, x20, [sp, #16]",
            "stp x21, x22, [sp, #32]",
            "str x23, [sp, #48]",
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
            "mov x2, x21",
            // [sp, #{frame_forward}]: the `Forward` that `dispatch` stores.
            "add x3, x22, #{frame_forward}",
            "bl {dispatch}",
            "mov sp, x22",
            "cbz x21, 3f",
            "mov x0, x21",
            "bl {release}",
            "3:",
            "ldr x23, [sp, #{frame_forward} + {forward_handler}]",
            "cbz x23, 5f",
            // Restore the alternate stack the kernel saved, which `dispatch`
            // disables on the private stack once the target has a filter.
            // Otherwise it is unchanged and the call fails, harmlessly, since
            // the handler runs on it. The kernel leaves an `SS_AUTODISARM`
            // one disabled while the handler runs, and `dispatch` keeps it
            // disabled for a handler it moves off it.
            "cbz x21, 4f",
            "ldr x9, [sp, #{frame_forward} + {forward_stack}]",
            "cbnz x9, 4f",
            "ldr w9, [x20, #{uc_stack_flags}]",
            "tst w9, #{ss_disable}",
            "b.ne 4f",
            "tst w9, #{ss_autodisarm}",
            "b.ne 4f",
            "add x0, x20, #{uc_stack}",
            "mov x1, xzr",
            "mov x8, #{sys_sigaltstack}",
            "svc #0",
            "4:",
            "mov x0, #{sig_setmask}",
            "add x1, sp, #{frame_forward} + {forward_mask}",
            "mov x2, xzr",
            "mov x3, #8",
            "mov x8, #{sys_rt_sigprocmask}",
            "svc #0",
            "mov x0, #{sigsys}",
            "mov x1, x19",
            "mov x2, x20",
            "ldr x9, [sp, #{frame_forward} + {forward_stack}]",
            "cbz x9, 6f",
            "mov sp, x9",
            "6:",
            "blr x23",
            "mov sp, x22",
            "ldr x9, [x20, #{uc_sigmask}]",
            "and x9, x9, #~(1 << ({sigsys} - 1))",
            "str x9, [x20, #{uc_sigmask}]",
            "5:",
            "ldr x23, [sp, #48]",
            "ldp x21, x22, [sp, #32]",
            "ldp x19, x20, [sp, #16]",
            "ldp x29, x30, [sp], #96",
            "ret",
            acquire = sym crate::sigsys::stack::acquire,
            dispatch = sym crate::sigsys::dispatch,
            release = sym crate::sigsys::stack::release,
            frame_forward = const 64,
            forward_handler = const super::FORWARD_HANDLER,
            forward_mask = const super::FORWARD_MASK,
            forward_stack = const super::FORWARD_STACK,
            uc_stack = const UC_STACK,
            uc_stack_flags = const UC_STACK_FLAGS,
            uc_sigmask = const UC_SIGMASK,
            ss_disable = const SS_DISABLE,
            ss_autodisarm = const SS_AUTODISARM,
            sys_sigaltstack = const Sysno::sigaltstack as usize,
            sys_rt_sigprocmask = const Sysno::rt_sigprocmask as usize,
            sig_setmask = const SIG_SETMASK,
            sigsys = const SIGSYS,
        );
    }
}

pub use imp::{RED_ZONE, Ucontext, handler, restorer};
