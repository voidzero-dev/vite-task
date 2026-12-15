use std::{
    os::{
        fd::AsRawFd as _,
        unix::{
            ffi::OsStrExt as _,
            fs::{PermissionsExt as _, symlink},
            net::UnixListener,
        },
    },
    vec::Vec,
};

use allocator_api2::alloc::Global;
use fspy_nostd::CWD;
use linux_raw_sys::errno::{ELOOP, ENOTDIR};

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

/// An ELF64 header for this architecture with one program header, a
/// `PT_INTERP` naming `path` unless `path` is `None`.
fn image(path: Option<&[u8]>) -> Vec<u8> {
    let path = path.unwrap_or_default();
    let start = EHDR_SIZE + PHDR_SIZE;
    let mut bytes = std::vec![0; start + path.len()];
    bytes[0..7].copy_from_slice(b"\x7fELF\x02\x01\x01");
    bytes[16..18].copy_from_slice(&abi::ET_DYN.to_le_bytes());
    bytes[18..20].copy_from_slice(&MACHINE.to_le_bytes());
    bytes[20..24].copy_from_slice(&1_u32.to_le_bytes());
    bytes[32..40].copy_from_slice(&(EHDR_SIZE as u64).to_le_bytes());
    bytes[52..54].copy_from_slice(&u16::try_from(EHDR_SIZE).unwrap().to_le_bytes());
    bytes[54..56].copy_from_slice(&u16::try_from(PHDR_SIZE).unwrap().to_le_bytes());
    bytes[56..58].copy_from_slice(&1_u16.to_le_bytes());
    let phdr = &mut bytes[EHDR_SIZE..start];
    let p_type = if path.is_empty() { abi::PT_NULL } else { abi::PT_INTERP };
    phdr[0..4].copy_from_slice(&p_type.to_le_bytes());
    phdr[8..16].copy_from_slice(&(start as u64).to_le_bytes());
    phdr[32..40].copy_from_slice(&(path.len() as u64).to_le_bytes());
    bytes[start..].copy_from_slice(path);
    bytes
}

/// A temporary working directory for the exec.
struct Dir {
    dir: tempfile::TempDir,
    fd: std::fs::File,
}

impl Dir {
    fn new() -> Self {
        let dir = tempfile::tempdir().unwrap();
        let fd = std::fs::File::open(dir.path()).unwrap();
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
        check(cwd, b"exe", Global)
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
    // Linkers may pad `PT_INTERP` with extra NULs.
    assert_eq!(dir.check(&image(Some(b"ld.so\0\0\0"))), Ok(()));
    assert_eq!(dir.check(&std::fs::read("/proc/self/exe").unwrap()), Ok(()));
}

#[test]
fn fails_like_open_exec_for_an_interpreter_it_cannot_open() {
    let dir = Dir::new();
    dir.write("not-executable", &image(None), 0o644);
    dir.write("file", b"", 0o755);
    std::fs::create_dir(dir.dir.path().join("dir")).unwrap();
    symlink("loop", dir.dir.path().join("loop")).unwrap();
    let fifo = std::ffi::CString::new(dir.dir.path().join("fifo").as_os_str().as_bytes()).unwrap();
    // SAFETY: `fifo` is a NUL-terminated path.
    assert_eq!(unsafe { libc::mkfifo(fifo.as_ptr(), 0o755) }, 0);
    let _socket = UnixListener::bind(dir.dir.path().join("socket")).unwrap();
    std::fs::set_permissions(dir.dir.path().join("socket"), std::fs::Permissions::from_mode(0o755))
        .unwrap();
    let cases: [(&[u8], Error); 9] = [
        (b"missing\0", Error::NOENT),
        (b"/nonexistent/ld.so\0", Error::NOENT),
        (b"\0\0", Error::NOENT),
        (b"file/ld.so\0", errno(ENOTDIR)),
        (b"loop\0", errno(ELOOP)),
        (b"not-executable\0", Error::ACCES),
        (b"dir\0", Error::ACCES),
        // Opening a FIFO would block until a writer opens it.
        (b"fifo\0", Error::ACCES),
        (b"socket\0", Error::ACCES),
    ];
    for (path, expected) in cases {
        assert_eq!(dir.check(&image(Some(path))), Err(expected), "{path:?}");
    }
}

#[test]
fn fails_with_elibbad_for_an_interpreter_that_is_not_a_native_elf() {
    let dir = Dir::new();
    dir.write("script", &[b'#'; EHDR_SIZE], 0o755);
    let mut bad_phentsize = image(None);
    bad_phentsize[54] = 0;
    dir.write("bad-phentsize", &bad_phentsize, 0o755);
    for path in [&b"script\0"[..], b"bad-phentsize\0"] {
        assert_eq!(dir.check(&image(Some(path))), Err(errno(ELIBBAD)), "{path:?}");
    }
    dir.write("short", b"\x7fELF", 0o755);
    assert_eq!(dir.check(&image(Some(b"short\0"))), Err(errno(EIO)));
    // The kernel reads the interpreter's whole program-header table.
    let mut truncated_phdrs = image(None);
    truncated_phdrs[56..58].copy_from_slice(&2_u16.to_le_bytes());
    dir.write("truncated-phdrs", &truncated_phdrs, 0o755);
    assert_eq!(dir.check(&image(Some(b"truncated-phdrs\0"))), Err(errno(ELIBBAD)));
}

#[test]
fn fails_with_enoexec_for_a_malformed_executable() {
    let dir = Dir::new();
    // `PT_INTERP` must be NUL-terminated and at least two bytes long.
    assert_eq!(dir.check(&image(Some(b"ld.so"))), Err(Error::NOEXEC));
    assert_eq!(dir.check(&image(Some(b"\0"))), Err(Error::NOEXEC));
    let mut bad_phentsize = image(None);
    bad_phentsize[54] = 0;
    assert_eq!(dir.check(&bad_phentsize), Err(Error::NOEXEC));
    let mut truncated_phdrs = image(None);
    truncated_phdrs.truncate(EHDR_SIZE + 8);
    assert_eq!(dir.check(&truncated_phdrs), Err(Error::NOEXEC));
    // The kernel reads the whole table before acting on the first
    // `PT_INTERP`, so a table that ends past the file fails even when that
    // entry is readable.
    let mut truncated_after_interp = image(Some(b"missing\0"));
    truncated_after_interp[56..58].copy_from_slice(&2_u16.to_le_bytes());
    assert_eq!(dir.check(&truncated_after_interp), Err(Error::NOEXEC));
}
