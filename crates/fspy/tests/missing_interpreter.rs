//! Exec of an ELF whose `PT_INTERP` file is missing fails with `ENOENT`, as
//! the kernel's exec does, rather than after the calling program is gone.
//! This happens to glibc programs on musl systems.
#![cfg(target_os = "linux")]
use std::{
    os::unix::fs::PermissionsExt as _,
    path::{Path, PathBuf},
};

use fspy::error::SpawnError;
use test_log::test;

/// Writes a copy of this test binary into `dir` with its `PT_INTERP`
/// replaced by a missing path, or returns `None` for a static binary.
fn missing_interpreter_copy(dir: &Path, name: &str) -> Option<PathBuf> {
    let mut bytes = std::fs::read("/proc/self/exe").unwrap();
    let u16_at = |bytes: &[u8], at: usize| u16::from_le_bytes([bytes[at], bytes[at + 1]]);
    let u64_at = |bytes: &[u8], at: usize| {
        usize::try_from(u64::from_le_bytes(bytes[at..at + 8].try_into().unwrap())).unwrap()
    };
    let (phoff, phentsize, phnum) =
        (u64_at(&bytes, 32), usize::from(u16_at(&bytes, 54)), usize::from(u16_at(&bytes, 56)));
    let interp = (0..phnum).map(|index| phoff + index * phentsize).find(|&phdr| {
        u32::from_le_bytes(bytes[phdr..phdr + 4].try_into().unwrap()) == 3 // PT_INTERP
    })?;
    let (offset, len) = (u64_at(&bytes, interp + 8), u64_at(&bytes, interp + 32));
    let missing = b"/nonexistent/ld.so\0";
    assert!(missing.len() <= len, "PT_INTERP too short to rewrite");
    let path = &mut bytes[offset..offset + len];
    path.fill(0);
    path[..missing.len()].copy_from_slice(missing);
    let copy = dir.join(name);
    std::fs::write(&copy, bytes).unwrap();
    std::fs::set_permissions(&copy, std::fs::Permissions::from_mode(0o755)).unwrap();
    Some(copy)
}

#[test(tokio::test)]
async fn spawn_fails_with_enoent() -> anyhow::Result<()> {
    let dir = tempfile::tempdir()?;
    let Some(program) = missing_interpreter_copy(dir.path(), "program") else {
        return Ok(());
    };
    let error = match fspy::Command::new(program).spawn() {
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
    let Some(program) = missing_interpreter_copy(dir.path(), "program") else {
        return Ok(());
    };
    let mut command = fspy::Command::new("/bin/sh");
    command.args(["-c", r#""$0" 2>/dev/null; exit $?"#]).arg(program);
    let (mut child, tracker) = command.spawn()?;
    let status = child.wait().await?;
    tracker.finish()?;
    // The shell's code for a program that is not found.
    assert_eq!(status.code(), Some(127));
    Ok(())
}

#[test(tokio::test)]
async fn shell_path_search_moves_on_to_the_next_entry() -> anyhow::Result<()> {
    let dir = tempfile::tempdir()?;
    let (first, second) = (dir.path().join("a"), dir.path().join("b"));
    std::fs::create_dir(&first)?;
    std::fs::create_dir(&second)?;
    if missing_interpreter_copy(&first, "tool").is_none() {
        return Ok(());
    }
    let fallback = second.join("tool");
    std::fs::write(&fallback, "#!/bin/sh\nexit 42\n")?;
    std::fs::set_permissions(&fallback, std::fs::Permissions::from_mode(0o755))?;
    let mut command = fspy::Command::new("/bin/sh");
    command
        .args(["-c", "tool"])
        .env("PATH", format!("{}:{}:/usr/bin:/bin", first.display(), second.display()));
    let (mut child, tracker) = command.spawn()?;
    let status = child.wait().await?;
    tracker.finish()?;
    assert_eq!(status.code(), Some(42));
    Ok(())
}
