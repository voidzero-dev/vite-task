//! What the kernel's ELF loader (`load_elf_binary` in `fs/binfmt_elf.c`)
//! checks before its point of no return.
//!
//! fspy execs its launcher, not the program, so the kernel never runs these
//! checks on the program. The launcher only finds a problem after the
//! calling program is gone, when it can no longer fail the exec.

use allocator_api2::alloc::Allocator;
use elf::{
    abi,
    endian::LittleEndian,
    file::{self, Class, FileHeader},
};
use fspy_nostd::{
    BorrowedFd, Error, Result,
    fs::{Mode, OFlags, openat},
    io::pread,
};

use crate::exec::c_path;

const EHDR_SIZE: usize = 64;

#[cfg(target_arch = "aarch64")]
const MACHINE: u16 = abi::EM_AARCH64;
#[cfg(target_arch = "x86_64")]
const MACHINE: u16 = abi::EM_X86_64;

/// Returns whether `header`, the first bytes of a file, starts an ELF header
/// for an image the launcher loads: native little-endian ELF64, `ET_EXEC` or
/// `ET_DYN`.
fn is_native_executable(header: &[u8]) -> bool {
    let Some(ident) =
        header.get(..16).and_then(|ident| file::parse_ident::<LittleEndian>(ident).ok())
    else {
        return false;
    };
    ident.1 == Class::ELF64
        && header
            .get(16..EHDR_SIZE)
            .and_then(|tail| FileHeader::parse_tail(ident, tail).ok())
            .is_some_and(|header| {
                header.e_machine == MACHINE && matches!(header.e_type, abi::ET_DYN | abi::ET_EXEC)
            })
}

/// Fails as the kernel's exec would for `program`, which resolution found
/// executable and which is not a `#!` script. Relative paths resolve in
/// `cwd`.
///
/// A file that is not an ELF image the launcher can load fails with
/// `ENOEXEC`, as the kernel fails a file no binary format accepts.
pub fn check<A: Allocator>(cwd: BorrowedFd<'_>, program: &[u8], allocator: A) -> Result<()> {
    let program = c_path(program, allocator)?;
    let file = openat(cwd, program.as_c_str(), OFlags::RDONLY | OFlags::CLOEXEC, Mode::empty())?;
    let mut header = [0; EHDR_SIZE];
    let len = pread(file.as_fd(), &mut header, 0)?;
    if !is_native_executable(&header[..len]) {
        return Err(Error::NOEXEC);
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use allocator_api2::alloc::Global;
    use fspy_nostd::CWD;

    use super::*;

    #[test]
    fn recognizes_native_executable_headers() {
        let native = std::fs::read("/proc/self/exe").unwrap();
        assert!(is_native_executable(&native[..EHDR_SIZE]));
        assert!(!is_native_executable(&native[..EHDR_SIZE - 1]));
        assert!(!is_native_executable(b"#!/bin/sh\n"));

        // ELF64 header offsets of `e_type` and `e_machine`.
        let with_field = |offset: usize, value: u16| {
            let mut header = native[..EHDR_SIZE].to_vec();
            header[offset..offset + 2].copy_from_slice(&value.to_le_bytes());
            header
        };
        assert!(!is_native_executable(&with_field(16, abi::ET_REL)));
        assert!(!is_native_executable(&with_field(18, abi::EM_RISCV)));
    }

    #[test]
    fn checks_the_program_header() {
        assert_eq!(check(CWD, b"/proc/self/exe", Global), Ok(()));
        assert_eq!(check(CWD, b"/proc/self/status", Global), Err(Error::NOEXEC));
        assert_eq!(check(CWD, b"/nonexistent", Global), Err(Error::NOENT));
    }
}
