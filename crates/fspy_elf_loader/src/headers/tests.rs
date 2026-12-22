use std::{alloc::Global, vec::Vec};

use fspy_nostd::{
    CWD,
    fs::{Mode, OFlags, openat},
};

use super::*;

#[test]
fn recognizes_native_executable_headers() {
    let native = std::fs::read("/proc/self/exe").unwrap();
    assert!(parse_header(&native[..EHDR_SIZE]).is_some());
    assert!(parse_header(&native[..EHDR_SIZE - 1]).is_none());
    assert!(parse_header(b"#!/bin/sh\n").is_none());

    // ELF64 header offsets of `e_type` and `e_machine`.
    let with_field = |offset: usize, value: u16| {
        let mut header = native[..EHDR_SIZE].to_vec();
        header[offset..offset + 2].copy_from_slice(&value.to_le_bytes());
        header
    };
    assert!(parse_header(&with_field(16, abi::ET_REL)).is_none());
    assert!(parse_header(&with_field(18, abi::EM_RISCV)).is_none());
}

/// An ELF64 header for this architecture with a program header for each of
/// `interpreters`: a `PT_INTERP` holding its bytes, or a `PT_NULL` for
/// `None`.
fn image(interpreters: &[Option<&[u8]>]) -> Vec<u8> {
    let mut bytes = std::vec![0; EHDR_SIZE + interpreters.len() * PHDR_SIZE];
    bytes[0..7].copy_from_slice(b"\x7fELF\x02\x01\x01");
    bytes[16..18].copy_from_slice(&abi::ET_DYN.to_le_bytes());
    bytes[18..20].copy_from_slice(&MACHINE.to_le_bytes());
    bytes[20..24].copy_from_slice(&1_u32.to_le_bytes());
    bytes[32..40].copy_from_slice(&(EHDR_SIZE as u64).to_le_bytes());
    bytes[52..54].copy_from_slice(&u16::try_from(EHDR_SIZE).unwrap().to_le_bytes());
    bytes[54..56].copy_from_slice(&u16::try_from(PHDR_SIZE).unwrap().to_le_bytes());
    bytes[56..58].copy_from_slice(&u16::try_from(interpreters.len()).unwrap().to_le_bytes());
    for (index, path) in interpreters.iter().enumerate() {
        let path = path.unwrap_or_default();
        let offset = bytes.len() as u64;
        let phdr = &mut bytes[EHDR_SIZE + index * PHDR_SIZE..][..PHDR_SIZE];
        let p_type = if path.is_empty() { abi::PT_NULL } else { abi::PT_INTERP };
        phdr[0..4].copy_from_slice(&p_type.to_le_bytes());
        phdr[8..16].copy_from_slice(&offset.to_le_bytes());
        phdr[32..40].copy_from_slice(&(path.len() as u64).to_le_bytes());
        bytes.extend_from_slice(path);
    }
    bytes
}

/// Reads the headers of a file holding `bytes`.
fn read(bytes: &[u8]) -> Result<Elf<Global>> {
    let file = tempfile::NamedTempFile::new().unwrap();
    std::fs::write(file.path(), bytes).unwrap();
    let path = std::ffi::CString::new(file.path().as_os_str().as_encoded_bytes()).unwrap();
    let path = CStr::from_units_with_nul(path.as_bytes_with_nul()).unwrap();
    let fd = openat(CWD, path, OFlags::RDONLY | OFlags::CLOEXEC, Mode::empty()).unwrap();
    Elf::read(fd.as_fd(), Global)
}

fn interpreter(bytes: &[u8]) -> Result<Option<Vec<u8>>> {
    read(bytes).map(|elf| elf.interpreter().map(|path| path.as_units().to_vec()))
}

#[test]
fn reads_the_first_pt_interp() {
    assert_eq!(interpreter(&image(&[None])), Ok(None));
    assert_eq!(interpreter(&image(&[Some(b"ld.so\0")])), Ok(Some(b"ld.so".to_vec())));
    // Linkers may pad `PT_INTERP` with extra NULs.
    assert_eq!(interpreter(&image(&[Some(b"ld.so\0\0\0")])), Ok(Some(b"ld.so".to_vec())));
    // The kernel uses the first `PT_INTERP` and ignores the others, even
    // malformed ones.
    assert_eq!(
        interpreter(&image(&[None, Some(b"ld.so\0"), Some(b"other")])),
        Ok(Some(b"ld.so".to_vec()))
    );
    // An empty path is the open's to fail, with `ENOENT`.
    assert_eq!(interpreter(&image(&[Some(b"\0\0")])), Ok(Some(std::vec![])));
}

#[test]
fn fails_with_enoexec_where_the_kernel_does() {
    let mut too_many_phdrs = image(&[None]);
    too_many_phdrs[56..58].copy_from_slice(&0xffff_u16.to_le_bytes());
    let mut bad_phentsize = image(&[None]);
    bad_phentsize[54] = 0;
    // `pread` fails an offset past `i64::MAX` with `EINVAL`.
    let mut negative_phoff = image(&[None]);
    negative_phoff[32..40].copy_from_slice(&u64::MAX.to_le_bytes());
    let mut truncated_phdrs = image(&[None]);
    truncated_phdrs.truncate(EHDR_SIZE + 8);
    let cases: [(&str, Vec<u8>); 9] = [
        ("not ELF", b"#!/bin/sh\n".to_vec()),
        ("truncated header", image(&[None])[..EHDR_SIZE - 1].to_vec()),
        ("no program headers", image(&[])),
        ("too many program headers", too_many_phdrs),
        ("bad program-header size", bad_phentsize),
        ("truncated program headers", truncated_phdrs),
        ("program headers past i64::MAX", negative_phoff),
        // The kernel requires `PT_INTERP` to end with a NUL ...
        ("unterminated PT_INTERP", image(&[Some(b"ld.so")])),
        // ... and to be at least 2 bytes long.
        ("1-byte PT_INTERP", image(&[Some(b"\0")])),
    ];
    for (case, bytes) in cases {
        assert_eq!(read(&bytes).err(), Some(Error::NOEXEC), "{case}");
    }
}
