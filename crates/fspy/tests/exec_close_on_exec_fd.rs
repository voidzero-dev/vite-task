//! An exec of `/proc/self/fd/<fd>` runs the file open there even when the
//! descriptor is close-on-exec: the kernel opens the file before it closes
//! such descriptors. glibc's and musl's `fexecve` exec this path on kernels
//! without `execveat`. Under fspy, the launcher loads the file the exec was
//! checked against, rather than opening the path again once the descriptor
//! is closed.
#![cfg(target_os = "linux")]

mod test_utils;

use std::{
    fs::File,
    os::{fd::AsRawFd as _, unix::process::CommandExt as _},
};

use test_log::test;

#[test(tokio::test)]
async fn exec_of_a_close_on_exec_descriptor_runs_its_file() -> anyhow::Result<()> {
    track_fn!((), |()| {
        // std opens files close-on-exec.
        let file = File::open("/bin/true").unwrap();
        let status = std::process::Command::new(format!("/proc/self/fd/{}", file.as_raw_fd()))
            // BusyBox picks the applet from `argv[0]`.
            .arg0("true")
            .status()
            .unwrap();
        assert!(status.success(), "{status}");
    })
    .await?;
    Ok(())
}
