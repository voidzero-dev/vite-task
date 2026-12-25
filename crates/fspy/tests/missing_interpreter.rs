//! Exec of an ELF whose `PT_INTERP` file is missing fails with `ENOENT`, as
//! the kernel's exec does, rather than after the calling program is gone.
//! This happens to glibc programs on musl systems.
#![cfg(target_os = "linux")]

mod test_utils;

use std::{
    os::unix::fs::PermissionsExt as _,
    path::{Path, PathBuf},
};

use fspy::error::SpawnError;
use test_log::test;

/// Writes an ELF executable for this architecture into `dir` whose
/// `PT_INTERP` names a missing file. The kernel's exec fails on the
/// interpreter before it looks at anything else, so the image needs no
/// loadable segments.
fn missing_interpreter_elf(dir: &Path, name: &str) -> PathBuf {
    #[cfg(target_arch = "aarch64")]
    const EM_NATIVE: u16 = 183; // EM_AARCH64
    #[cfg(target_arch = "x86_64")]
    const EM_NATIVE: u16 = 62; // EM_X86_64
    const EHDR_SIZE: u16 = 64;
    const PHDR_SIZE: u16 = 56;
    const PT_INTERP: u32 = 3;
    let interp = b"/nonexistent/ld.so\0";
    let interp_offset = u64::from(EHDR_SIZE + PHDR_SIZE);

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
    bytes.extend_from_slice(&1_u16.to_le_bytes()); // e_phnum
    bytes.resize(usize::from(EHDR_SIZE), 0);
    bytes.extend_from_slice(&PT_INTERP.to_le_bytes());
    bytes.extend_from_slice(&4_u32.to_le_bytes()); // p_flags: PF_R
    bytes.extend_from_slice(&interp_offset.to_le_bytes()); // p_offset
    bytes.extend_from_slice(&[0; 16]); // p_vaddr, p_paddr
    let interp_len = u64::try_from(interp.len()).unwrap();
    bytes.extend_from_slice(&interp_len.to_le_bytes()); // p_filesz
    bytes.extend_from_slice(&interp_len.to_le_bytes()); // p_memsz
    bytes.extend_from_slice(&1_u64.to_le_bytes()); // p_align
    bytes.extend_from_slice(interp);

    let path = dir.join(name);
    std::fs::write(&path, bytes).unwrap();
    std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o755)).unwrap();
    path
}

#[test(tokio::test)]
async fn spawn_fails_with_enoent() -> anyhow::Result<()> {
    let dir = tempfile::tempdir()?;
    let program = missing_interpreter_elf(dir.path(), "program");
    let error = match fspy::Command::new(program).spawn(|mut cmd| cmd.spawn()) {
        Err(SpawnError::OsSpawn(error)) => error,
        Err(error) => panic!("expected an OS spawn error, got {error:?}"),
        Ok(_) => panic!("expected an OS spawn error, got a child"),
    };
    assert_eq!(error.raw_os_error(), Some(libc::ENOENT));
    Ok(())
}

#[test(tokio::test)]
async fn traced_exec_fails_with_enoent() -> anyhow::Result<()> {
    let dir = tempfile::tempdir()?;
    let program = missing_interpreter_elf(dir.path(), "program");
    let mut command = fspy::Command::new("/bin/sh");
    command.args(["-c", r#""$0" 2>/dev/null; exit $?"#]).arg(program);
    let (mut child, tracker) = command.spawn(|mut cmd| cmd.spawn())?;
    let status = child.wait()?;
    tracker.finish()?;
    // The shell's code for a program that is not found.
    assert_eq!(status.code(), Some(127));
    Ok(())
}

/// `execvp` moves on to the next `PATH` entry when an exec fails with
/// `ENOENT`. Shells differ here (bash stops at the first entry it finds), so
/// the search runs through libc.
#[test(tokio::test)]
async fn path_search_moves_on_to_the_next_entry() -> anyhow::Result<()> {
    let dir = tempfile::tempdir()?;
    let (first, second) = (dir.path().join("a"), dir.path().join("b"));
    std::fs::create_dir(&first)?;
    std::fs::create_dir(&second)?;
    missing_interpreter_elf(&first, "tool");
    let fallback = second.join("tool");
    std::fs::write(&fallback, "#!/bin/sh\nexit 42\n")?;
    std::fs::set_permissions(&fallback, std::fs::Permissions::from_mode(0o755))?;
    let path = format!("{}:{}:/usr/bin:/bin", first.display(), second.display());
    track_fn!(path, |path: String| {
        let status = std::process::Command::new("tool").env("PATH", path).status().unwrap();
        assert_eq!(status.code(), Some(42));
    })
    .await?;
    Ok(())
}
