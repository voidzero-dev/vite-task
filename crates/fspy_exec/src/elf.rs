//! The checks that the kernel's ELF loader (`load_elf_binary` in
//! `fs/binfmt_elf.c`) makes before its point of no return and that real
//! programs fail.
//!
//! fspy execs its launcher, not the program, so the kernel never runs these
//! checks on the program. The launcher only finds a problem after the
//! calling program is gone, when it can no longer fail the exec.

use core::alloc::Allocator;

use fspy_elf_loader::Elf;
use fspy_nostd::{
    BorrowedFd, Result,
    fs::{AccessFlags, faccessat},
};

#[cfg(test)]
mod tests;

/// Fails as the kernel's exec would for the program open at `file`, the
/// file that runs once `#!` is handled. A relative `PT_INTERP` resolves in
/// `cwd`.
///
/// - The headers must be ones the launcher loads, read with the same
///   [`Elf::read`] the launcher reads them with. Others fail as the kernel's
///   ELF loader fails them, mostly with `ENOEXEC`.
/// - An interpreter that is missing or not executable fails with the errno
///   of `open_exec`, such as `ENOENT` or `EACCES`.
///
/// Other ways an interpreter can fail to load are not checked; see the
/// crate's README.
pub fn check<A: Allocator + Clone>(
    cwd: BorrowedFd<'_>,
    file: BorrowedFd<'_>,
    allocator: A,
) -> Result<()> {
    let elf = Elf::read(file, allocator)?;
    let Some(interpreter) = elf.interpreter() else {
        return Ok(());
    };
    // `open_exec` needs exec permission on a mount that allows it;
    // `faccessat` checks both and fails a lookup with the same errno.
    faccessat(cwd, interpreter, AccessFlags::X_OK)
}
