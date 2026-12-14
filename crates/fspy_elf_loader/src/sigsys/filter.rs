//! The seccomp filter that traps the target's syscalls.
//!
//! Syscalls issued from the launcher's own code, including the handler's
//! replays, pass. A trapped syscall raises `SIGSYS` in the calling thread.
//! `clone3` and `io_uring_setup` fail with `ENOSYS`: glibc's `posix_spawn`
//! then falls back to `clone`, which cannot reset the `SIGSYS` handler as
//! `clone3`'s `CLONE_CLEAR_SIGHAND` does, and runtimes fall back from
//! `io_uring`, whose requests the filter never sees.

use core::{mem::offset_of, ops::Range};

use allocator_api2::{alloc::Allocator, vec::Vec};
use fspy_nostd::{Error, Result};
use linux_raw_sys::{
    errno::ENOSYS,
    general::SIGSYS,
    prctl::PR_SET_NO_NEW_PRIVS,
    ptrace::{
        BPF_ABS, BPF_JEQ, BPF_JGE, BPF_JMP, BPF_K, BPF_LD, BPF_RET, BPF_W, SECCOMP_RET_ALLOW,
        SECCOMP_RET_ERRNO, SECCOMP_RET_TRAP, SECCOMP_SET_MODE_FILTER, seccomp_data, sock_filter,
        sock_fprog,
    },
};
use syscalls::Sysno;

#[cfg(target_arch = "x86_64")]
pub const AUDIT_ARCH: u32 = linux_raw_sys::ptrace::AUDIT_ARCH_X86_64;
#[cfg(target_arch = "aarch64")]
pub const AUDIT_ARCH: u32 = linux_raw_sys::ptrace::AUDIT_ARCH_AARCH64;

#[expect(clippy::cast_possible_truncation, reason = "cBPF opcodes fit in u16")]
const LD: u16 = (BPF_LD | BPF_W | BPF_ABS) as u16;
#[expect(clippy::cast_possible_truncation, reason = "cBPF opcodes fit in u16")]
const JEQ: u16 = (BPF_JMP | BPF_JEQ | BPF_K) as u16;
#[expect(clippy::cast_possible_truncation, reason = "cBPF opcodes fit in u16")]
const JGE: u16 = (BPF_JMP | BPF_JGE | BPF_K) as u16;
#[expect(clippy::cast_possible_truncation, reason = "cBPF opcodes fit in u16")]
const RET: u16 = (BPF_RET | BPF_K) as u16;

#[expect(clippy::cast_possible_truncation, reason = "seccomp_data offsets fit in u32")]
const NR: u32 = offset_of!(seccomp_data, nr) as u32;
#[expect(clippy::cast_possible_truncation, reason = "seccomp_data offsets fit in u32")]
const ARCH: u32 = offset_of!(seccomp_data, arch) as u32;
// Little-endian: the low word of a 64-bit field comes first.
#[expect(clippy::cast_possible_truncation, reason = "seccomp_data offsets fit in u32")]
const IP_LO: u32 = offset_of!(seccomp_data, instruction_pointer) as u32;
const IP_HI: u32 = IP_LO + 4;
#[expect(clippy::cast_possible_truncation, reason = "seccomp_data offsets fit in u32")]
const ARG0_LO: u32 = offset_of!(seccomp_data, args) as u32;

pub struct Filter<A: Allocator> {
    instructions: Vec<sock_filter, A>,
}

impl<A: Allocator> Filter<A> {
    fn push(&mut self, code: u16, k: u32) -> usize {
        self.instructions.push(sock_filter { code, jt: 0, jf: 0, k });
        self.instructions.len() - 1
    }

    /// Points a jump's true branch at `target`.
    fn jt(&mut self, jump: usize, target: usize) {
        self.instructions[jump].jt = u8::try_from(target - jump - 1).unwrap();
    }

    /// Points a jump's false branch at `target`.
    fn jf(&mut self, jump: usize, target: usize) {
        self.instructions[jump].jf = u8::try_from(target - jump - 1).unwrap();
    }
}

/// Builds the filter in `allocator`. It traps `trapped` and `rt_sigaction` on
/// `SIGSYS` unless issued from `code`, the launcher's executable range.
pub fn build<A: Allocator>(
    code: &Range<u64>,
    trapped: impl Iterator<Item = Sysno>,
    allocator: A,
) -> Filter<A> {
    let hi = |address: u64| u32::try_from(address >> 32).unwrap();
    #[expect(clippy::cast_possible_truncation, reason = "takes the low word")]
    let lo = |address: u64| address as u32;
    assert!(
        !code.is_empty() && hi(code.start) == hi(code.end - 1),
        "the launcher code must not cross a 4 GiB boundary"
    );

    let mut filter = Filter { instructions: Vec::new_in(allocator) };
    filter.push(LD, ARCH);
    let native = filter.push(JEQ, AUDIT_ARCH);
    filter.push(LD, NR);
    let clone3 = filter.push(JEQ, Sysno::clone3 as u32);
    let io_uring = filter.push(JEQ, Sysno::io_uring_setup as u32);
    let sigaction = filter.push(JEQ, Sysno::rt_sigaction as u32);
    for sysno in trapped {
        filter.push(JEQ, sysno as u32);
    }
    // The trapped syscalls' jumps lie between `sigaction` and this return.
    let traps = sigaction + 1..filter.push(RET, SECCOMP_RET_ALLOW);

    let sigaction_check = filter.push(LD, ARG0_LO);
    let sigsys = filter.push(JEQ, SIGSYS);
    let ip_check = filter.push(LD, IP_HI);
    let same_hi = filter.push(JEQ, hi(code.start));
    filter.push(LD, IP_LO);
    let above_start = filter.push(JGE, lo(code.start));
    // `code.end` may be exactly at the next 4 GiB boundary, where its low
    // word wraps to 0 and every address in the high word is below it.
    let below_end = (lo(code.end) != 0).then(|| filter.push(JGE, lo(code.end)));
    let trap = filter.push(RET, SECCOMP_RET_TRAP);
    let allow = filter.push(RET, SECCOMP_RET_ALLOW);
    let enosys = filter.push(RET, SECCOMP_RET_ERRNO | ENOSYS);

    filter.jf(native, allow);
    filter.jt(clone3, enosys);
    filter.jt(io_uring, enosys);
    filter.jt(sigaction, sigaction_check);
    for jump in traps {
        filter.jt(jump, ip_check);
    }
    filter.jf(sigsys, allow);
    filter.jf(same_hi, trap);
    filter.jf(above_start, trap);
    match below_end {
        Some(jump) => {
            filter.jt(jump, trap);
            filter.jf(jump, allow);
        }
        None => filter.jt(above_start, allow),
    }
    filter
}

/// Installs `filter` on the calling thread, which children inherit.
///
/// # Errors
///
/// Returns the error from `prctl(PR_SET_NO_NEW_PRIVS)` or `seccomp`.
pub fn install<A: Allocator>(filter: &Filter<A>) -> Result<()> {
    let program = sock_fprog {
        len: u16::try_from(filter.instructions.len()).unwrap(),
        filter: filter.instructions.as_ptr().cast_mut(),
    };
    // SAFETY: `program` points at `filter`'s instructions, which outlive the
    // calls; the kernel copies them.
    unsafe {
        syscalls::syscall!(Sysno::prctl, PR_SET_NO_NEW_PRIVS, 1, 0, 0, 0).and_then(|_| {
            syscalls::syscall!(Sysno::seccomp, SECCOMP_SET_MODE_FILTER, 0, &raw const program)
        })
    }
    .map(drop)
    .map_err(|errno| Error::from_raw_os_error(errno.into_raw()))
}

#[cfg(test)]
mod tests {
    use allocator_api2::alloc::Global;

    use super::*;

    fn run(filter: &Filter<Global>, nr: Sysno, ip: u64, arg0: u64) -> u32 {
        let data = seccomp_data {
            nr: nr as i32,
            arch: AUDIT_ARCH,
            instruction_pointer: ip,
            args: [arg0, 0, 0, 0, 0, 0],
        };
        // SAFETY: `seccomp_data` is plain old data.
        let bytes = unsafe {
            core::slice::from_raw_parts((&raw const data).cast::<u8>(), size_of::<seccomp_data>())
        };
        let mut accumulator = 0;
        let mut pc = 0;
        loop {
            let instruction = filter.instructions[pc];
            pc += 1;
            match instruction.code {
                LD => {
                    let offset = instruction.k as usize;
                    accumulator = u32::from_ne_bytes(bytes[offset..offset + 4].try_into().unwrap());
                }
                JEQ | JGE => {
                    let taken = if instruction.code == JEQ {
                        accumulator == instruction.k
                    } else {
                        accumulator >= instruction.k
                    };
                    pc += usize::from(if taken { instruction.jt } else { instruction.jf });
                }
                RET => return instruction.k,
                code => panic!("unexpected opcode {code}"),
            }
        }
    }

    #[test]
    fn traps_listed_syscalls_outside_the_launcher() {
        let code = 0x5500_0000_1000..0x5500_0000_9000;
        let filter = build(&code, [Sysno::openat].into_iter(), Global);
        let target = 0x7f00_0000_0000;
        assert_eq!(run(&filter, Sysno::openat, target, 0), SECCOMP_RET_TRAP);
        assert_eq!(run(&filter, Sysno::openat, code.start, 0), SECCOMP_RET_ALLOW);
        assert_eq!(run(&filter, Sysno::openat, code.end - 1, 0), SECCOMP_RET_ALLOW);
        assert_eq!(run(&filter, Sysno::openat, code.end, 0), SECCOMP_RET_TRAP);
        assert_eq!(run(&filter, Sysno::openat, code.start - 1, 0), SECCOMP_RET_TRAP);
        assert_eq!(run(&filter, Sysno::read, target, 0), SECCOMP_RET_ALLOW);
        assert_eq!(run(&filter, Sysno::rt_sigaction, target, SIGSYS.into()), SECCOMP_RET_TRAP);
        assert_eq!(run(&filter, Sysno::rt_sigaction, target, 2), SECCOMP_RET_ALLOW);
        assert_eq!(run(&filter, Sysno::clone3, target, 0), SECCOMP_RET_ERRNO | ENOSYS);
    }

    #[test]
    fn handles_code_ending_at_a_4_gib_boundary() {
        let code = 0x2_ffff_0000..0x3_0000_0000;
        let filter = build(&code, [Sysno::openat].into_iter(), Global);
        assert_eq!(run(&filter, Sysno::openat, code.end - 1, 0), SECCOMP_RET_ALLOW);
        assert_eq!(run(&filter, Sysno::openat, code.end, 0), SECCOMP_RET_TRAP);
        assert_eq!(run(&filter, Sysno::openat, code.start - 1, 0), SECCOMP_RET_TRAP);
    }
}
