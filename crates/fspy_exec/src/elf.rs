//! The checks that the kernel's ELF loader (`load_elf_binary` in
//! `fs/binfmt_elf.c`) makes before its point of no return and that real
//! programs fail.
//!
//! fspy execs its launcher, not the program, so the kernel never runs these
//! checks on the program. The launcher only finds a problem after the
//! calling program is gone, when it can no longer fail the exec.

use allocator_api2::{alloc::Allocator, vec::Vec};
use elf::{
    abi,
    endian::LittleEndian,
    file::{self, Class, FileHeader},
    segment::SegmentTable,
};
use fspy_nostd::{
    BorrowedFd, CStr, Error, Fat, Result,
    fs::{AccessFlags, Mode, OFlags, faccessat, openat},
    io::pread,
};

use crate::exec::c_path;

#[cfg(test)]
mod tests;

const EHDR_SIZE: usize = 64;
const PHDR_SIZE: usize = 56;

#[cfg(target_arch = "aarch64")]
const MACHINE: u16 = abi::EM_AARCH64;
#[cfg(target_arch = "x86_64")]
const MACHINE: u16 = abi::EM_X86_64;

/// Linux UAPI `PATH_MAX`, the kernel's limit on a `PT_INTERP` segment.
const PATH_MAX: usize = 4096;

/// The kernel's limit on a program-header table (`load_elf_phdrs`).
const MAX_PHDRS_SIZE: usize = 65536;

/// Parses `bytes`, the first bytes of a file, as the ELF header of an image
/// the launcher loads: native little-endian ELF64, `ET_EXEC` or `ET_DYN`.
fn parse_header(bytes: &[u8]) -> Option<FileHeader<LittleEndian>> {
    let ident = file::parse_ident::<LittleEndian>(bytes.get(..16)?).ok()?;
    if ident.1 != Class::ELF64 {
        return None;
    }
    let header = FileHeader::parse_tail(ident, bytes.get(16..EHDR_SIZE)?).ok()?;
    (header.e_machine == MACHINE && matches!(header.e_type, abi::ET_DYN | abi::ET_EXEC))
        .then_some(header)
}

/// Fills `buf` from `offset`, failing a short read with `ENOEXEC`.
fn pread_exact(fd: BorrowedFd<'_>, buf: &mut [u8], offset: u64) -> Result<()> {
    if pread(fd, buf, offset)? == buf.len() { Ok(()) } else { Err(Error::NOEXEC) }
}

/// Fails as the kernel's exec would for `program`, the file that runs once
/// `#!` is handled. Relative paths, including a relative `PT_INTERP`,
/// resolve in `cwd`.
///
/// - A file that is not an ELF image the launcher can load fails with
///   `ENOEXEC`, as the kernel fails a file no binary format accepts. So does
///   one whose program headers or first `PT_INTERP` cannot be read.
/// - An interpreter that is missing or not executable fails with the errno
///   of `open_exec`, such as `ENOENT` or `EACCES`.
///
/// Other ways an interpreter can fail to load are not checked; see the
/// crate's README.
pub fn check<A: Allocator + Clone>(
    cwd: BorrowedFd<'_>,
    program: &[u8],
    allocator: A,
) -> Result<()> {
    let program = c_path(program, allocator.clone())?;
    let file = openat(cwd, program.as_c_str(), OFlags::RDONLY | OFlags::CLOEXEC, Mode::empty())?;
    let file = file.as_fd();
    let mut header = [0; EHDR_SIZE];
    let len = pread(file, &mut header, 0)?;
    let Some(header) = parse_header(&header[..len]) else {
        return Err(Error::NOEXEC);
    };

    let size = usize::from(header.e_phnum) * PHDR_SIZE;
    if usize::from(header.e_phentsize) != PHDR_SIZE || size > MAX_PHDRS_SIZE {
        return Err(Error::NOEXEC);
    }
    let mut phdrs = Vec::new_in(allocator.clone());
    phdrs.resize(size, 0);
    pread_exact(file, &mut phdrs, header.e_phoff)?;
    let Some(interp) = SegmentTable::new(LittleEndian, Class::ELF64, &phdrs)
        .iter()
        .find(|phdr| phdr.p_type == abi::PT_INTERP)
    else {
        return Ok(());
    };

    let len = usize::try_from(interp.p_filesz).map_err(|_| Error::NOEXEC)?;
    if len > PATH_MAX {
        return Err(Error::NOEXEC);
    }
    let mut path = Vec::new_in(allocator);
    path.resize(len, 0);
    pread_exact(file, &mut path, interp.p_offset)?;
    // The kernel requires a NUL at the end, then uses the bytes up to the
    // first one.
    if path.last() != Some(&0) {
        return Err(Error::NOEXEC);
    }
    let nul = path.iter().position(|&unit| unit == 0).unwrap_or(len - 1);
    let path = CStr::<Fat>::from_units_with_nul(&path[..=nul]).ok_or(Error::NOEXEC)?;
    // `open_exec` needs exec permission on a mount that allows it;
    // `faccessat` checks both and fails a lookup with the same errno.
    faccessat(cwd, path, AccessFlags::X_OK)
}
