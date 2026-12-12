//! Point the kernel's records of this process at the loaded program.
//!
//! The kernel's exec records where the program's code, initial stack,
//! argument and environment strings, and auxiliary vector lie. `/proc/<pid>`
//! shows them: `cmdline`, `environ`, `auxv`, the `stat` addresses and the
//! `[stack]` label in `maps`. After the loader's exec they describe the
//! loader. One unprivileged `PR_SET_MM_MAP` call points them at the program.

use core::{mem::size_of, ops::Range, ptr};

use fspy_nostd::{
    BorrowedFd, CStr, CWD, Thin,
    env::{AuxEntry, InitialStack},
    fs::{Mode, OFlags, openat},
    io,
};
use linux_raw_sys::prctl::{PR_SET_MM, PR_SET_MM_MAP, prctl_mm_map};
use syscalls::Sysno;

use crate::stack::Strings;

/// Points the kernel's records of this process at the program whose
/// executable segments span `code` and whose initial stack, at `sp`, holds
/// `strings`, as the kernel's exec would have. The data and heap records stay
/// as they are.
///
/// Best effort: kernels without `CONFIG_CHECKPOINT_RESTORE`, and seccomp
/// filters that deny the call, keep the loader's records.
///
/// # Safety
///
/// `sp` must point to the initial stack that `stack::build` laid out.
pub unsafe fn publish(code: &Range<usize>, sp: *const usize, strings: &Strings) {
    let Ok(stat) = openat(
        CWD,
        CStr::<Thin>::from(c"/proc/self/stat"),
        OFlags::RDONLY | OFlags::CLOEXEC,
        Mode::empty(),
    ) else {
        return;
    };
    let Some([start_data, end_data, start_brk]) = stat_fields(stat.as_fd(), [45, 46, 47]) else {
        return;
    };
    drop(stat);
    // SAFETY: `brk(0)` only reports the current break.
    let Ok(brk) = (unsafe { syscalls::syscall1(Sysno::brk, 0) }) else {
        return;
    };
    // SAFETY: the caller supplies the initial stack, which lives on.
    let auxv = unsafe { InitialStack::from_ptr(sp) }.auxv();
    // `AT_NULL` included. The vector fits the kernel's copy: it has no more
    // entries than the loader's own, which the kernel saved.
    let Ok(auxv_size) = u32::try_from((auxv.len() + 1) * size_of::<AuxEntry>()) else {
        return;
    };
    let map = prctl_mm_map {
        start_code: code.start as u64,
        end_code: code.end as u64,
        start_data,
        end_data,
        start_brk,
        brk: brk as u64,
        start_stack: sp.addr() as u64,
        arg_start: strings.args.start as u64,
        arg_end: strings.args.end as u64,
        env_start: strings.envs.start as u64,
        env_end: strings.envs.end as u64,
        // From `sp`, whose provenance covers `AT_NULL` too.
        auxv: sp.with_addr(auxv.as_ptr().addr()).cast_mut().cast(),
        auxv_size,
        // Changing the `exe` link needs privilege.
        exe_fd: u32::MAX,
    };
    // SAFETY: the kernel reads `map` and the auxiliary vector it points to,
    // both alive for the call. The fifth argument must be 0.
    let _ = unsafe {
        syscalls::syscall5(
            Sysno::prctl,
            PR_SET_MM as usize,
            PR_SET_MM_MAP as usize,
            ptr::from_ref(&map).expose_provenance(),
            size_of::<prctl_mm_map>(),
            0,
        )
    };
}

/// Reads the numeric fields `wanted`, numbered as in `proc_pid_stat(5)` and
/// from 3 on, from the `stat` file open as `fd`.
pub fn stat_fields<const N: usize>(fd: BorrowedFd<'_>, wanted: [usize; N]) -> Option<[u64; N]> {
    let mut parser = StatParser::new(wanted);
    let mut chunk = [0_u8; 64];
    loop {
        let len = io::read(fd, &mut chunk).ok()?;
        if len == 0 {
            return parser.finish();
        }
        parser.feed(&chunk[..len]);
    }
}

/// Reads numeric fields of a `stat` file a chunk at a time.
///
/// Field 2, `comm`, may hold spaces and `)`, but no later field holds `)`, so
/// field 3 starts after the last `)`.
struct StatParser<const N: usize> {
    wanted: [usize; N],
    values: [Option<u64>; N],
    /// Whether a wanted field held something other than a number.
    invalid: bool,
    /// The field being read.
    field: usize,
}

impl<const N: usize> StatParser<N> {
    const fn new(wanted: [usize; N]) -> Self {
        Self { wanted, values: [None; N], invalid: false, field: 1 }
    }

    fn feed(&mut self, bytes: &[u8]) {
        for &byte in bytes {
            match byte {
                // What came before was `comm`.
                b')' => *self = Self { field: 2, ..Self::new(self.wanted) },
                b' ' | b'\n' => self.field += 1,
                _ => {
                    let Some(index) = self.wanted.iter().position(|&field| field == self.field)
                    else {
                        continue;
                    };
                    let value = char::from(byte).to_digit(10).and_then(|digit| {
                        self.values[index].unwrap_or(0).checked_mul(10)?.checked_add(digit.into())
                    });
                    self.invalid |= value.is_none();
                    self.values[index] = value;
                }
            }
        }
    }

    fn finish(self) -> Option<[u64; N]> {
        if self.invalid {
            return None;
        }
        let mut values = [0; N];
        for (value, parsed) in values.iter_mut().zip(self.values) {
            *value = parsed?;
        }
        Some(values)
    }
}

#[cfg(test)]
mod tests {
    use super::StatParser;

    fn parse<const N: usize>(chunks: &[&[u8]], wanted: [usize; N]) -> Option<[u64; N]> {
        let mut parser = StatParser::new(wanted);
        for chunk in chunks {
            parser.feed(chunk);
        }
        parser.finish()
    }

    #[test]
    fn reads_fields_after_the_last_parenthesis() {
        let stat = b"42 (a) b) 7 8) S 1 2 3\n";
        assert_eq!(parse(&[stat], [4, 5, 6]), Some([1, 2, 3]));
        // Fed a byte at a time, as reads may split it anywhere.
        let bytes: std::vec::Vec<&[u8]> = stat.chunks(1).collect();
        assert_eq!(parse(&bytes, [4, 6]), Some([1, 3]));
    }

    #[test]
    fn rejects_missing_and_non_numeric_fields() {
        let stat: &[u8] = b"42 (sh) S 1 2\n";
        assert_eq!(parse(&[stat], [3]), None);
        assert_eq!(parse(&[stat], [6]), None);
        assert_eq!(parse(&[b"42 (sh) S 1 99999999999999999999\n"], [5]), None);
    }
}
