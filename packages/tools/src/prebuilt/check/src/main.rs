//! Checks a build of fspy at a `prebuilt-*` tag: runs itself under fspy
//! to read a file, then checks that fspy recorded the read.

use std::{env, fs, path::Path};

use fspy::PathAccess;
// Building vt embeds the tag's prebuilt addon; check.ts loads it in Node.
use vt as _;

fn main() {
    if let Some(path) = env::args_os().nth(1) {
        // The tracked run.
        fs::read(path).expect("read the file");
        return;
    }

    let file = Path::new(env!("CARGO_MANIFEST_DIR")).join("Cargo.toml");
    let mut command = fspy::Command::new(env::current_exe().expect("find the current executable"));
    command.arg(&file).envs(env::vars_os());

    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .expect("start a Tokio runtime");
    let accesses = runtime.block_on(async {
        let (mut child, tracker) = command.spawn().expect("spawn under fspy");
        let status = child.wait().await.expect("wait for the tracked run");
        assert!(status.success(), "the tracked run failed: {status}");
        tracker.finish().expect("fspy tracked the whole run")
    });

    // fspy reports verbatim paths on Windows.
    #[cfg(windows)]
    let tracked_file = {
        let mut verbatim = std::ffi::OsString::from(r"\\?\");
        verbatim.push(&file);
        std::path::PathBuf::from(verbatim)
    };
    #[cfg(not(windows))]
    let tracked_file = file.clone();
    let recorded = accesses
        .iter()
        .any(|access| matches!(access, PathAccess::Read(path) if path.to_path() == tracked_file));
    assert!(
        recorded,
        "fspy didn't record the read of {}. It recorded: {:?}",
        file.display(),
        accesses.iter().collect::<Vec<_>>(),
    );
    println!("fspy recorded the read of {}", file.display());
}
