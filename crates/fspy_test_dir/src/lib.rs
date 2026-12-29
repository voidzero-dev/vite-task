//! Temporary directories for the tests of fspy's crates. See the README for when to
//! use this instead of `tempfile`.

#[cfg(unix)]
use std::os::unix::fs::DirBuilderExt as _;
use std::{
    env, fs, io,
    path::{Path, PathBuf},
    process,
    sync::atomic::{AtomicU32, Ordering},
};

/// A directory that is deleted with its contents when this is dropped.
#[derive(Debug)]
pub struct TempDir {
    path: PathBuf,
}

impl TempDir {
    #[must_use]
    pub fn path(&self) -> &Path {
        &self.path
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.path);
    }
}

/// Creates an empty directory, only accessible by this user on Unix, in the
/// system's temporary directory.
///
/// # Errors
///
/// Fails if the directory can't be created.
pub fn tempdir() -> io::Result<TempDir> {
    static NEXT: AtomicU32 = AtomicU32::new(0);

    let parent = env::temp_dir();
    #[cfg_attr(not(unix), expect(unused_mut, reason = "only Unix has a mode to set"))]
    let mut builder = fs::DirBuilder::new();
    #[cfg(unix)]
    builder.mode(0o700);
    loop {
        let index = NEXT.fetch_add(1, Ordering::Relaxed);
        let path = parent.join(format!("fspy-test-{}-{index}", process::id()));
        match builder.create(&path) {
            Ok(()) => return Ok(TempDir { path }),
            // Left behind by a killed process that had the same ID.
            Err(error) if error.kind() == io::ErrorKind::AlreadyExists => {}
            Err(error) => return Err(error),
        }
    }
}
