//! What the kernel's ELF loader (`load_elf_binary` in `fs/binfmt_elf.c`)
//! reads from a file before its point of no return, and how it fails there.
//!
//! The same reading serves both fspy's check before the launcher is exec'd
//! and the loading inside the launcher, so the two cannot disagree on which
//! files load.

use alloc::vec::Vec;
use core::alloc::Allocator;

use elf::{
    abi,
    endian::LittleEndian,
    file::{self, Class, FileHeader},
    segment::SegmentTable,
};
use fspy_nostd::{BorrowedFd, CStr, Error, Fat, Result, io::pread};

#[cfg(test)]
mod tests;

pub const EHDR_SIZE: usize = 64;
pub const PHDR_SIZE: usize = 56;

#[cfg(target_arch = "aarch64")]
pub const MACHINE: u16 = abi::EM_AARCH64;
#[cfg(target_arch = "x86_64")]
pub const MACHINE: u16 = abi::EM_X86_64;

/// Linux UAPI `PATH_MAX`, the kernel's limit on a `PT_INTERP` segment.
const PATH_MAX: usize = 4096;

/// The kernel's limit on a program-header table (`load_elf_phdrs`).
const MAX_PHDRS_SIZE: usize = 65536;

/// The headers of an ELF image this crate loads: native little-endian ELF64,
/// `ET_EXEC` or `ET_DYN`.
pub struct Elf<A: Allocator> {
    header: FileHeader<LittleEndian>,
    /// The program-header table.
    phdrs: Vec<u8, A>,
    /// The path of the first `PT_INTERP`, up to and including its first NUL.
    interpreter: Option<Vec<u8, A>>,
}

/// Parses `bytes`, the first bytes of a file, as the ELF header of an image
/// this crate loads.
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

impl<A: Allocator + Clone> Elf<A> {
    /// Reads the headers of the ELF image open at `fd` as the kernel's exec
    /// reads them before its point of no return, and fails as it would
    /// there.
    ///
    /// # Errors
    ///
    /// - `ENOEXEC` for a file that is not an image this crate loads, as the
    ///   kernel fails a file no binary format accepts; for a program-header
    ///   table that is empty, oversized or cannot be read; and for a first
    ///   `PT_INTERP` that is too short or long, is cut off by the end of the
    ///   file, or doesn't end with a NUL.
    /// - The errno of a failed read of the ELF header or `PT_INTERP`.
    pub fn read(fd: BorrowedFd<'_>, allocator: A) -> Result<Self> {
        let mut header = [0; EHDR_SIZE];
        let len = pread(fd, &mut header, 0)?;
        let header = parse_header(&header[..len]).ok_or(Error::NOEXEC)?;

        let size = usize::from(header.e_phnum) * PHDR_SIZE;
        if usize::from(header.e_phentsize) != PHDR_SIZE || size == 0 || size > MAX_PHDRS_SIZE {
            return Err(Error::NOEXEC);
        }
        let mut phdrs = Vec::new_in(allocator.clone());
        phdrs.resize(size, 0);
        // `load_elf_phdrs` fails any read of the table, not just a short one,
        // with `ENOEXEC`.
        if pread(fd, &mut phdrs, header.e_phoff) != Ok(size) {
            return Err(Error::NOEXEC);
        }

        // The kernel uses the first `PT_INTERP` and ignores any others.
        let interpreter = SegmentTable::new(LittleEndian, Class::ELF64, &phdrs)
            .iter()
            .find(|phdr| phdr.p_type == abi::PT_INTERP);
        let interpreter = if let Some(interpreter) = interpreter {
            let len = usize::try_from(interpreter.p_filesz).map_err(|_| Error::NOEXEC)?;
            if !(2..=PATH_MAX).contains(&len) {
                return Err(Error::NOEXEC);
            }
            let mut path = Vec::new_in(allocator);
            path.resize(len, 0);
            pread_exact(fd, &mut path, interpreter.p_offset)?;
            // The kernel requires a NUL at the end, then uses the bytes up
            // to the first one. Linkers may pad with extra NULs.
            if path.last() != Some(&0) {
                return Err(Error::NOEXEC);
            }
            let nul = path.iter().position(|&unit| unit == 0).unwrap_or(len - 1);
            path.truncate(nul + 1);
            Some(path)
        } else {
            None
        };
        Ok(Self { header, phdrs, interpreter })
    }
}

impl<A: Allocator> Elf<A> {
    /// The path of the ELF interpreter, which may be empty, or `None` for an
    /// image without `PT_INTERP`.
    #[must_use]
    pub fn interpreter(&self) -> Option<CStr<'_, Fat>> {
        // SAFETY: `read` keeps the path up to and including its first NUL.
        self.interpreter.as_ref().map(|path| unsafe { CStr::from_units_with_nul_unchecked(path) })
    }

    pub(crate) const fn header(&self) -> &FileHeader<LittleEndian> {
        &self.header
    }

    pub(crate) fn segments(&self) -> SegmentTable<'_, LittleEndian> {
        SegmentTable::new(LittleEndian, Class::ELF64, &self.phdrs)
    }

    /// The program-header table's size in the file.
    pub(crate) const fn phdrs_len(&self) -> usize {
        self.phdrs.len()
    }
}
