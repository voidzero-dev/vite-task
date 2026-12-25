//! Exec of an ELF without program headers (`e_phnum == 0`) fails with
//! `ENOEXEC`, as the kernel's exec does, rather than after the calling
//! program is gone, when the launcher finds it cannot load the file.
#![cfg(target_os = "linux")]

mod test_utils;

use std::{
    os::unix::fs::PermissionsExt as _,
    path::{Path, PathBuf},
};

use fspy::error::SpawnError;
use test_log::test;

/// Writes an ELF header for this architecture, with no program headers,
/// into `dir`.
fn elf_without_program_headers(dir: &Path) -> PathBuf {
    #[cfg(target_arch = "aarch64")]
    const EM_NATIVE: u16 = 183; // EM_AARCH64
    #[cfg(target_arch = "x86_64")]
    const EM_NATIVE: u16 = 62; // EM_X86_64
    const EHDR_SIZE: u16 = 64;
    const PHDR_SIZE: u16 = 56;

    let mut bytes = Vec::new();
    bytes.extend_from_slice(b"\x7fELF\x02\x01\x01");
    bytes.resize(16, 0);
    bytes.extend_from_slice(&3_u16.to_le_bytes()); // e_type: ET_DYN
    bytes.extend_from_slice(&EM_NATIVE.to_le_bytes());
    bytes.extend_from_slice(&1_u32.to_le_bytes()); // e_version
    bytes.extend_from_slice(&0_u64.to_le_bytes()); // e_entry
    bytes.extend_from_slice(&u64::from(EHDR_SIZE).to_le_bytes()); // e_phoff
    bytes.extend_from_slice(&0_u64.to_le_bytes()); // e_shoff
    bytes.extend_from_slice(&0_u32.to_le_bytes()); // e_flags
    bytes.extend_from_slice(&EHDR_SIZE.to_le_bytes());
    bytes.extend_from_slice(&PHDR_SIZE.to_le_bytes());
    bytes.extend_from_slice(&0_u16.to_le_bytes()); // e_phnum
    bytes.resize(usize::from(EHDR_SIZE), 0);

    let path = dir.join("program");
    std::fs::write(&path, bytes).unwrap();
    std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o755)).unwrap();
    path
}

#[test(tokio::test)]
async fn spawn_fails_with_enoexec() -> anyhow::Result<()> {
    let dir = tempfile::tempdir()?;
    let program = elf_without_program_headers(dir.path());
    let error = match fspy::Command::new(program).spawn(|mut cmd| cmd.spawn()) {
        Err(SpawnError::OsSpawn(error)) => error,
        Err(error) => panic!("expected an OS spawn error, got {error:?}"),
        Ok(_) => panic!("expected an OS spawn error, got a child"),
    };
    assert_eq!(error.raw_os_error(), Some(libc::ENOEXEC));
    Ok(())
}

#[test(tokio::test)]
async fn traced_exec_fails_with_enoexec() -> anyhow::Result<()> {
    let dir = tempfile::tempdir()?;
    let program = elf_without_program_headers(dir.path());
    let program = program.to_str().unwrap().to_owned();
    track_fn!(program, |program: String| {
        let error = std::process::Command::new(program).status().unwrap_err();
        assert_eq!(error.raw_os_error(), Some(libc::ENOEXEC));
    })
    .await?;
    Ok(())
}
