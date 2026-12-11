// The SIGSYS runtime needs Linux seccomp.
#![cfg(target_os = "linux")]

use std::process::{Command, Stdio};

use ntest::timeout;

const LAUNCHER: &str = env!("CARGO_BIN_FILE_FSPY_ELF_LOADER_TEST_LAUNCHER");
const FIXTURE_SIGSYS: &str = env!("FIXTURE_SIGSYS");

#[test]
#[timeout(10_000)]
fn target_runs_with_trapped_syscalls() {
    let output = Command::new(LAUNCHER)
        .args(["--test-interceptor", FIXTURE_SIGSYS, "sigsys"])
        .env_clear()
        .env("FIXTURE_IMAGE", FIXTURE_SIGSYS)
        .stdin(Stdio::null())
        .output()
        .unwrap();
    assert_eq!(output.status.code(), Some(0), "{output:?}");
    assert_eq!(output.stdout, b"sigsys-ok\n");
}
