use std::{
    alloc::Global,
    fs::File,
    os::{
        fd::AsRawFd as _,
        unix::fs::{PermissionsExt as _, symlink},
    },
    vec::Vec,
};

use fspy_os::{CWD, Error};

use super::*;

const EHDR_SIZE: usize = 64;
const PHDR_SIZE: usize = 56;

#[cfg(target_arch = "aarch64")]
const MACHINE: u16 = elf::abi::EM_AARCH64;
#[cfg(target_arch = "x86_64")]
const MACHINE: u16 = elf::abi::EM_X86_64;

/// Checks the program in `file`, run in `cwd`.
fn check_file(cwd: BorrowedFd<'_>, file: &File) -> Result<()> {
    // SAFETY: `file` stays open while borrowed.
    check(cwd, unsafe { BorrowedFd::borrow_raw(file.as_raw_fd()) }, Global)
}

#[test]
fn checks_the_program_header() {
    let check_path = |path: &str| check_file(CWD, &File::open(path).unwrap());
    assert_eq!(check_path("/proc/self/exe"), Ok(()));
    assert_eq!(check_path("/proc/self/status"), Err(Error::NOEXEC));
}

/// An ELF64 header for this architecture with one program header, a
/// `PT_INTERP` naming `path` unless `path` is `None`.
fn image(path: Option<&[u8]>) -> Vec<u8> {
    let path = path.unwrap_or_default();
    let start = EHDR_SIZE + PHDR_SIZE;
    let mut bytes = std::vec![0; start + path.len()];
    bytes[0..7].copy_from_slice(b"\x7fELF\x02\x01\x01");
    bytes[16..18].copy_from_slice(&elf::abi::ET_DYN.to_le_bytes());
    bytes[18..20].copy_from_slice(&MACHINE.to_le_bytes());
    bytes[20..24].copy_from_slice(&1_u32.to_le_bytes());
    bytes[32..40].copy_from_slice(&(EHDR_SIZE as u64).to_le_bytes());
    bytes[52..54].copy_from_slice(&u16::try_from(EHDR_SIZE).unwrap().to_le_bytes());
    bytes[54..56].copy_from_slice(&u16::try_from(PHDR_SIZE).unwrap().to_le_bytes());
    bytes[56..58].copy_from_slice(&1_u16.to_le_bytes());
    let phdr = &mut bytes[EHDR_SIZE..start];
    let p_type = if path.is_empty() { elf::abi::PT_NULL } else { elf::abi::PT_INTERP };
    phdr[0..4].copy_from_slice(&p_type.to_le_bytes());
    phdr[8..16].copy_from_slice(&(start as u64).to_le_bytes());
    phdr[32..40].copy_from_slice(&(path.len() as u64).to_le_bytes());
    bytes[start..].copy_from_slice(path);
    bytes
}

/// A temporary working directory for the exec.
struct Dir {
    dir: fspy_test_dir::TempDir,
    fd: File,
}

impl Dir {
    fn new() -> Self {
        let dir = fspy_test_dir::tempdir().unwrap();
        let fd = File::open(dir.path()).unwrap();
        Self { dir, fd }
    }

    fn write(&self, name: &str, bytes: &[u8], mode: u32) {
        let path = self.dir.path().join(name);
        std::fs::write(&path, bytes).unwrap();
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(mode)).unwrap();
    }

    /// Checks an exec of `exe`, holding `bytes`, run in this directory.
    fn check(&self, bytes: &[u8]) -> Result<()> {
        self.write("exe", bytes, 0o755);
        // SAFETY: `self.fd` stays open while borrowed.
        let cwd = unsafe { BorrowedFd::borrow_raw(self.fd.as_raw_fd()) };
        check_file(cwd, &File::open(self.dir.path().join("exe")).unwrap())
    }
}

#[test]
fn accepts_an_executable_without_pt_interp() {
    assert_eq!(Dir::new().check(&image(None)), Ok(()));
}

#[test]
fn accepts_an_existing_executable_interpreter() {
    let dir = Dir::new();
    dir.write("ld.so", &image(None), 0o755);
    assert_eq!(dir.check(&image(Some(b"ld.so\0"))), Ok(()));
    assert_eq!(dir.check(&std::fs::read("/proc/self/exe").unwrap()), Ok(()));
}

#[test]
fn fails_like_open_exec_for_an_interpreter_it_cannot_open() {
    let dir = Dir::new();
    dir.write("not-executable", &image(None), 0o644);
    dir.write("file", b"", 0o755);
    symlink("loop", dir.dir.path().join("loop")).unwrap();
    let cases: [(&[u8], Error); 6] = [
        (b"missing\0", Error::NOENT),
        (b"/nonexistent/ld.so\0", Error::NOENT),
        (b"\0\0", Error::NOENT),
        (b"file/ld.so\0", Error::NOTDIR),
        (b"loop\0", Error::from_raw_os_error(libc::ELOOP)),
        (b"not-executable\0", Error::ACCES),
    ];
    for (path, expected) in cases {
        assert_eq!(dir.check(&image(Some(path))), Err(expected), "{path:?}");
    }
}
