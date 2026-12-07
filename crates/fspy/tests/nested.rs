mod test_utils;

use fspy::{PathAccess, error::SpawnError};
use test_log::test;
use test_utils::{assert_contains, command_for_fn};
use tokio_util::sync::CancellationToken;

#[test(tokio::test)]
async fn nested_spawn_returns_already_traced_and_plain_spawn_is_tracked_by_outer()
-> anyhow::Result<()> {
    let dir = tempfile::tempdir()?;
    let target = dir.path().canonicalize()?.join("grandchild-input.txt");
    std::fs::write(&target, b"hello from grandchild")?;
    let target_str = target.to_str().unwrap().to_owned();

    let accesses = track_fn!(target_str, |target_str: String| {
        let rt = tokio::runtime::Builder::new_current_thread().enable_all().build().unwrap();
        rt.block_on(async move {
            let sub_cmd = command_for_fn!(target_str, |target_str: String| {
                let contents = std::fs::read(&target_str).unwrap();
                assert_eq!(contents, b"hello from grandchild");
            });
            let err = fspy::Command::from(sub_cmd.clone())
                .spawn(CancellationToken::new())
                .await
                .err()
                .expect("nested fspy::Command::spawn should fail with AlreadyTraced");
            assert!(
                matches!(err, SpawnError::AlreadyTraced),
                "expected SpawnError::AlreadyTraced, got {err:?}"
            );

            // Falling back to a plain spawn lets the outer fspy session record
            // the grandchild's file accesses.
            let mut plain_cmd = std::process::Command::from(sub_cmd);
            let status = plain_cmd.status().expect("plain fallback spawn should succeed");
            assert!(status.success());
        });
    })
    .await?;

    assert_contains(&accesses, &target, PathAccess::Read);
    Ok(())
}
