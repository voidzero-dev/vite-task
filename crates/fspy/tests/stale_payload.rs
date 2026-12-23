//! A program may run others with an environment saved in an earlier tracked run,
//! which holds that run's payload. The new run must track them all the same.
#![cfg(target_os = "macos")]

mod test_utils;

use fspy::PathAccess;
use test_log::test;
use test_utils::{assert_contains, track};

#[test(tokio::test)]
async fn stale_payload_in_the_environment() -> anyhow::Result<()> {
    let tmp_dir = tempfile::tempdir()?;
    let file = tmp_dir.path().canonicalize()?.join("file");
    std::fs::write(&file, "")?;

    let mut command = fspy::Command::new("/bin/sh");
    command.args(["-c", "FSPY_PAYLOAD=stale /bin/cat \"$0\""]).arg(&file);
    let accesses = track(command).await?;

    assert_contains(&accesses, &file, PathAccess::Read);
    Ok(())
}
