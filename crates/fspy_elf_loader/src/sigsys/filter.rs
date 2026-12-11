//! The seccomp filter that traps the target's syscalls.
//!
//! Syscalls issued from the launcher's own code, including the handler's
//! replays, pass. A trapped syscall raises `SIGSYS` in the calling thread,
//! with [`TRAP_DATA`] in `si_errno`, which tells it apart from a `SIGSYS`
//! that the target's own filter or `kill` raised.
//! `seccomp` and `prctl(PR_SET_SECCOMP)` trap, so the handler learns when
//! the target installs a filter of its own. A filter for every thread fails
//! with `EINVAL`, as on a kernel without `SECCOMP_FILTER_FLAG_TSYNC`: it could
//! reach a thread inside the handler with `SIGSYS` still blocked, which the
//! kernel kills once the filter traps one of its syscalls. Programs fall back
//! to installing the filter on each thread, as Firefox does.
//! `clone3` and `io_uring_setup` fail with `ENOSYS`: glibc's `posix_spawn`
//! then falls back to `clone`, which cannot reset the `SIGSYS` handler as
//! `clone3`'s `CLONE_CLEAR_SIGHAND` does, and runtimes fall back from
//! `io_uring`, whose requests the filter never sees.

use core::{mem::offset_of, ops::Range};

use allocator_api2::{alloc::Allocator, vec::Vec};
use fspy_nostd::{Error, Result};
use linux_raw_sys::{
    errno::{EINVAL, ENOSYS},
    prctl::{PR_SET_NO_NEW_PRIVS, PR_SET_SECCOMP},
    ptrace::{
        BPF_ABS, BPF_JEQ, BPF_JGE, BPF_JMP, BPF_JSET, BPF_K, BPF_LD, BPF_RET, BPF_W,
        SECCOMP_FILTER_FLAG_TSYNC, SECCOMP_FILTER_FLAG_TSYNC_ESRCH, SECCOMP_RET_ALLOW,
        SECCOMP_RET_DATA, SECCOMP_RET_ERRNO, SECCOMP_RET_TRAP, SECCOMP_SET_MODE_FILTER,
        seccomp_data, sock_filter, sock_fprog,
    },
};
use syscalls::Sysno;

#[cfg(target_arch = "x86_64")]
pub const AUDIT_ARCH: u32 = linux_raw_sys::ptrace::AUDIT_ARCH_X86_64;
#[cfg(target_arch = "aarch64")]
pub const AUDIT_ARCH: u32 = linux_raw_sys::ptrace::AUDIT_ARCH_AARCH64;

/// The `SECCOMP_RET_DATA` of this filter's traps, which the kernel passes
/// in `si_errno`. When the target's filter also traps a syscall, the newer
/// filter's data wins, so `si_errno` names the target's trap instead.
pub const TRAP_DATA: u32 = 0x5350;
const _: () = assert!(TRAP_DATA & !SECCOMP_RET_DATA == 0);

#[expect(clippy::cast_possible_truncation, reason = "cBPF opcodes fit in u16")]
const LD: u16 = (BPF_LD | BPF_W | BPF_ABS) as u16;
#[expect(clippy::cast_possible_truncation, reason = "cBPF opcodes fit in u16")]
const JEQ: u16 = (BPF_JMP | BPF_JEQ | BPF_K) as u16;
#[expect(clippy::cast_possible_truncation, reason = "cBPF opcodes fit in u16")]
const JGE: u16 = (BPF_JMP | BPF_JGE | BPF_K) as u16;
#[expect(clippy::cast_possible_truncation, reason = "cBPF opcodes fit in u16")]
const JSET: u16 = (BPF_JMP | BPF_JSET | BPF_K) as u16;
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
const ARG1_LO: u32 = ARG0_LO + 8;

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

/// Builds the filter in `allocator`. It traps `trapped`, `seccomp` and
/// `prctl(PR_SET_SECCOMP)` unless issued from `code`, the launcher's
/// executable range.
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
    for sysno in trapped {
        filter.push(JEQ, sysno as u32);
    }
    // The trapped syscalls' jumps lie between `io_uring` and `prctl`.
    let prctl = filter.push(JEQ, Sysno::prctl as u32);
    let traps = io_uring + 1..prctl;
    let seccomp = filter.push(JEQ, Sysno::seccomp as u32);
    filter.push(RET, SECCOMP_RET_ALLOW);
    let prctl_option = filter.push(LD, ARG0_LO);
    let set_seccomp = filter.push(JEQ, PR_SET_SECCOMP);
    // `seccomp` reads its flags as an `int`. Whatever the filter, since
    // programs probe for the flag with none, and whatever the operation,
    // since the kernel fails flags on the others with `EINVAL` too.
    // `TSYNC_ESRCH` came after `TSYNC`, so no kernel has only that one.
    let seccomp_flags = filter.push(LD, ARG1_LO);
    let tsync = filter.push(JSET, SECCOMP_FILTER_FLAG_TSYNC | SECCOMP_FILTER_FLAG_TSYNC_ESRCH);

    let ip_check = filter.push(LD, IP_HI);
    let same_hi = filter.push(JEQ, hi(code.start));
    filter.push(LD, IP_LO);
    let above_start = filter.push(JGE, lo(code.start));
    // `code.end` may be exactly at the next 4 GiB boundary, where its low
    // word wraps to 0 and every address in the high word is below it.
    let below_end = (lo(code.end) != 0).then(|| filter.push(JGE, lo(code.end)));
    let trap = filter.push(RET, SECCOMP_RET_TRAP | TRAP_DATA);
    let allow = filter.push(RET, SECCOMP_RET_ALLOW);
    let enosys = filter.push(RET, SECCOMP_RET_ERRNO | ENOSYS);
    let einval = filter.push(RET, SECCOMP_RET_ERRNO | EINVAL);

    filter.jf(native, allow);
    filter.jt(clone3, enosys);
    filter.jt(io_uring, enosys);
    for jump in traps {
        filter.jt(jump, ip_check);
    }
    filter.jt(prctl, prctl_option);
    filter.jt(set_seccomp, ip_check);
    filter.jf(set_seccomp, allow);
    filter.jt(seccomp, seccomp_flags);
    filter.jt(tsync, einval);
    filter.jf(tsync, ip_check);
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

    fn run(filter: &Filter<Global>, nr: Sysno, ip: u64) -> u32 {
        run_with_args(filter, nr, ip, [0, 0])
    }

    fn run_with_args(filter: &Filter<Global>, nr: Sysno, ip: u64, args: [u64; 2]) -> u32 {
        let data = seccomp_data {
            nr: nr as i32,
            arch: AUDIT_ARCH,
            instruction_pointer: ip,
            args: [args[0], args[1], 0, 0, 0, 0],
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
                JEQ | JGE | JSET => {
                    let taken = match instruction.code {
                        JEQ => accumulator == instruction.k,
                        JGE => accumulator >= instruction.k,
                        _ => accumulator & instruction.k != 0,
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
        assert_eq!(run(&filter, Sysno::openat, target), SECCOMP_RET_TRAP | TRAP_DATA);
        assert_eq!(run(&filter, Sysno::openat, code.start), SECCOMP_RET_ALLOW);
        assert_eq!(run(&filter, Sysno::openat, code.end - 1), SECCOMP_RET_ALLOW);
        assert_eq!(run(&filter, Sysno::openat, code.end), SECCOMP_RET_TRAP | TRAP_DATA);
        assert_eq!(run(&filter, Sysno::openat, code.start - 1), SECCOMP_RET_TRAP | TRAP_DATA);
        assert_eq!(run(&filter, Sysno::read, target), SECCOMP_RET_ALLOW);
        assert_eq!(run(&filter, Sysno::clone3, target), SECCOMP_RET_ERRNO | ENOSYS);
        let set_seccomp = u64::from(PR_SET_SECCOMP);
        let trap = SECCOMP_RET_TRAP | TRAP_DATA;
        assert_eq!(run_with_args(&filter, Sysno::prctl, target, [set_seccomp, 0]), trap);
        assert_eq!(
            run_with_args(&filter, Sysno::prctl, code.start, [set_seccomp, 0]),
            SECCOMP_RET_ALLOW
        );
        assert_eq!(run_with_args(&filter, Sysno::prctl, target, [15, 0]), SECCOMP_RET_ALLOW);
    }

    #[test]
    fn fails_seccomp_filters_for_every_thread() {
        let code = 0x5500_0000_1000..0x5500_0000_9000;
        let filter = build(&code, [Sysno::openat].into_iter(), Global);
        let target = 0x7f00_0000_0000;
        let filter_mode = u64::from(SECCOMP_SET_MODE_FILTER);
        let einval = SECCOMP_RET_ERRNO | EINVAL;
        assert_eq!(
            run_with_args(&filter, Sysno::seccomp, target, [filter_mode, 0]),
            SECCOMP_RET_TRAP | TRAP_DATA
        );
        assert_eq!(
            run_with_args(&filter, Sysno::seccomp, code.start, [filter_mode, 0]),
            SECCOMP_RET_ALLOW
        );
        for flags in [
            SECCOMP_FILTER_FLAG_TSYNC,
            SECCOMP_FILTER_FLAG_TSYNC_ESRCH,
            SECCOMP_FILTER_FLAG_TSYNC | 4,
        ] {
            assert_eq!(
                run_with_args(&filter, Sysno::seccomp, target, [filter_mode, flags.into()]),
                einval
            );
        }
        // The kernel reads only the flags' low word.
        assert_eq!(
            run_with_args(&filter, Sysno::seccomp, target, [filter_mode, 1 << 32]),
            SECCOMP_RET_TRAP | TRAP_DATA
        );
    }

    #[test]
    fn handles_code_ending_at_a_4_gib_boundary() {
        let code = 0x2_ffff_0000..0x3_0000_0000;
        let filter = build(&code, [Sysno::openat].into_iter(), Global);
        assert_eq!(run(&filter, Sysno::openat, code.end - 1), SECCOMP_RET_ALLOW);
        assert_eq!(run(&filter, Sysno::openat, code.end), SECCOMP_RET_TRAP | TRAP_DATA);
        assert_eq!(run(&filter, Sysno::openat, code.start - 1), SECCOMP_RET_TRAP | TRAP_DATA);
    }
}
