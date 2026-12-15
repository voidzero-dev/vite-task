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
    BorrowedFd, CStr, Error, Fat, Result,
    fs::{AccessFlags, Mode, OFlags, faccessat, fstat, openat},
    io::pread,
};
use linux_raw_sys::errno::{EIO, ELIBBAD};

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

const fn errno(code: u32) -> Error {
    Error::from_raw_os_error(code.cast_signed())
}

/// Returns whether `header`, the first bytes of a file, starts an ELF header
/// for an image the launcher loads: native little-endian ELF64, `ET_EXEC` or
/// `ET_DYN`.
fn is_native_executable(header: &[u8]) -> bool {
    parse_header(header).is_some_and(|header| matches!(header.e_type, abi::ET_DYN | abi::ET_EXEC))
}

/// Parses an ELF64 little-endian header for this architecture.
fn parse_header(bytes: &[u8]) -> Option<FileHeader<LittleEndian>> {
    let ident = file::parse_ident::<LittleEndian>(bytes.get(..16)?).ok()?;
    if ident.1 != Class::ELF64 {
        return None;
    }
    let header = FileHeader::parse_tail(ident, bytes.get(16..EHDR_SIZE)?).ok()?;
    (header.e_machine == MACHINE).then_some(header)
}

/// Whether the kernel's `load_elf_phdrs` accepts the program-header table's
/// shape.
fn phdrs_valid(header: &FileHeader<LittleEndian>) -> bool {
    let size = usize::from(header.e_phnum) * PHDR_SIZE;
    usize::from(header.e_phentsize) == PHDR_SIZE && size != 0 && size <= MAX_PHDRS_SIZE
}

/// Reads `buf.len()` bytes at `offset`. Returns `Ok(false)` for a short read,
/// which the kernel's `elf_read` reports as `EIO`.
fn pread_exact(fd: BorrowedFd<'_>, buf: &mut [u8], offset: u64) -> Result<bool> {
    Ok(pread(fd, buf, offset)? == buf.len())
}

/// Reads the program-header table that `header` describes, as the kernel's
/// `load_elf_phdrs` does, passing each entry to `on_phdr`. Returns `false`
/// when the table's shape is rejected or the table cannot be read in full.
///
/// The kernel reads the whole table before looking at any entry, so callers
/// act on what `on_phdr` saw only once this returns `true`.
fn read_phdrs(
    fd: BorrowedFd<'_>,
    header: &FileHeader<LittleEndian>,
    mut on_phdr: impl FnMut(&[u8; PHDR_SIZE]),
) -> bool {
    if !phdrs_valid(header) {
        return false;
    }
    let size = usize::from(header.e_phnum) * PHDR_SIZE;
    let mut chunk = [0; PHDR_SIZE * 16];
    let mut done = 0;
    while done < size {
        let chunk = &mut chunk[..(size - done).min(PHDR_SIZE * 16)];
        let offset = header.e_phoff.checked_add(done as u64);
        if !offset.is_some_and(|offset| pread_exact(fd, chunk, offset) == Ok(true)) {
            return false;
        }
        chunk.as_chunks::<PHDR_SIZE>().0.iter().for_each(&mut on_phdr);
        done += chunk.len();
    }
    true
}

/// Reads the little-endian field at `range` of a program header.
fn phdr_field(phdr: &[u8; PHDR_SIZE], range: core::ops::Range<usize>) -> u64 {
    let mut le = [0; 8];
    le[..range.len()].copy_from_slice(&phdr[range]);
    u64::from_le_bytes(le)
}

/// Fails as the kernel's exec would for `program`, the file that runs once
/// `#!` is handled. Relative paths, including a relative `PT_INTERP`,
/// resolve in `cwd`.
///
/// Mirrors `load_elf_binary` up to its point of no return:
/// - a file that is not an ELF image the launcher can load fails with
///   `ENOEXEC`, as the kernel fails a file no binary format accepts;
/// - a malformed or truncated program-header table, or a malformed
///   `PT_INTERP`, fails with `ENOEXEC`;
/// - an interpreter that cannot be opened for exec fails with the errno of
///   its lookup (`ENOENT`, `ENOTDIR`, `ELOOP`, `ENAMETOOLONG`, `EACCES`),
///   and anything but a regular file with `EACCES`;
/// - a short read fails with `EIO`;
/// - an interpreter that is not an ELF file for this architecture, or whose
///   program-header table is malformed or truncated, fails with `ELIBBAD`.
///
/// Like the kernel, only the first `PT_INTERP` counts. Limits of the
/// launcher's loader that the kernel does not share, such as a
/// fixed-address interpreter, are not checked.
pub fn check<A: Allocator>(cwd: BorrowedFd<'_>, program: &[u8], allocator: A) -> Result<()> {
    let program = c_path(program, allocator)?;
    let file = openat(cwd, program.as_c_str(), OFlags::RDONLY | OFlags::CLOEXEC, Mode::empty())?;
    let file = file.as_fd();
    let mut header = [0; EHDR_SIZE];
    let len = pread(file, &mut header, 0)?;
    if !is_native_executable(&header[..len]) {
        return Err(Error::NOEXEC);
    }
    let Some(header) = parse_header(&header) else {
        return Err(Error::NOEXEC);
    };
    let mut interp = None;
    let table_read = read_phdrs(file, &header, |phdr| {
        if interp.is_none() && phdr_field(phdr, 0..4) == u64::from(abi::PT_INTERP) {
            interp = Some((phdr_field(phdr, 8..16), phdr_field(phdr, 32..40)));
        }
    });
    if !table_read {
        return Err(Error::NOEXEC);
    }
    let Some((p_offset, p_filesz)) = interp else {
        return Ok(());
    };
    let Ok(len) = usize::try_from(p_filesz) else {
        return Err(Error::NOEXEC);
    };
    if !(2..=PATH_MAX).contains(&len) {
        return Err(Error::NOEXEC);
    }
    let mut path = [0; PATH_MAX];
    let path = &mut path[..len];
    if !pread_exact(file, path, p_offset)? {
        return Err(errno(EIO));
    }
    if path.last() != Some(&0) {
        return Err(Error::NOEXEC);
    }
    // The kernel uses the bytes up to the first NUL.
    let nul = path.iter().position(|&unit| unit == 0).unwrap_or(len - 1);
    let path = CStr::<Fat>::from_units_with_nul(&path[..=nul]).ok_or(Error::NOEXEC)?;
    check_interpreter(cwd, path)
}

/// Checks the interpreter as `open_exec` and the interpreter checks of
/// `load_elf_binary` do.
fn check_interpreter(cwd: BorrowedFd<'_>, path: CStr<'_, Fat>) -> Result<()> {
    // `open_exec` needs exec permission on a mount that allows it;
    // `faccessat` checks both.
    faccessat(cwd, path, AccessFlags::X_OK)?;
    // `open_exec` rejects anything but a regular file with `EACCES` before
    // opening it. An `O_PATH` descriptor can be checked without opening the
    // file, which would block on a FIFO or act on a device.
    let location = openat(cwd, path, OFlags::PATH | OFlags::CLOEXEC, Mode::empty())?;
    if !fstat(location.as_fd())?.is_file {
        return Err(Error::ACCES);
    }
    drop(location);
    // The kernel needs only exec permission here, but the launcher reads the
    // interpreter to load it, so an unreadable one fails now with `EACCES`
    // rather than in the launcher.
    let file = openat(cwd, path, OFlags::RDONLY | OFlags::CLOEXEC, Mode::empty())?;
    let file = file.as_fd();
    let mut header = [0; EHDR_SIZE];
    if !pread_exact(file, &mut header, 0)? {
        return Err(errno(EIO));
    }
    // The kernel also reads the interpreter's program-header table before
    // its point of no return, and fails with `ELIBBAD` when it cannot.
    match parse_header(&header) {
        Some(header) if read_phdrs(file, &header, |_| {}) => Ok(()),
        _ => Err(errno(ELIBBAD)),
    }
}
