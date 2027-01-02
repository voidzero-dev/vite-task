//! Artifacts embedded into the binary, and written to disk when first needed.

use std::{
    borrow::Cow,
    env, fs,
    io::{self, Write as _},
    path::{Path, PathBuf},
};

use xxhash_rust::xxh3::xxh3_128;

#[cfg(target_os = "linux")]
use crate::linux;

/// A file whose content is embedded into the binary at compile time.
///
/// It's written to disk as `{stem}_{hash}{extension}` of its file name. The
/// hash is the one a build script published for the content at compile time, if
/// any (see [`artifact!`](crate::artifact)). Otherwise it's the content's
/// xxh3-128, computed when the file is written. It gives three properties
/// without any coordination between processes:
///
/// - **No repeated writes.** [`Embedded::write_in`] returns the existing path
///   if the file is already there; repeated calls and re-runs skip I/O.
/// - **Correctness.** Two binaries with different embedded content produce
///   different filenames, so a stale file from an older build is never
///   mistaken for the current one.
/// - **Coexistence.** Multiple versions of an artifact (e.g. from different
///   builds of the host program on the same machine) share a folder without
///   overwriting each other.
#[derive(Clone, Copy)]
pub struct Embedded {
    pub(crate) file_name: &'static str,
    pub(crate) content: &'static [u8],
    /// The hash of `content` that a build script published, if any.
    pub(crate) hash: Option<&'static str>,
    #[cfg_attr(not(unix), expect(dead_code, reason = "only Unix has an executable bit"))]
    pub(crate) executable: bool,
}

impl Embedded {
    /// The hash in the written file's name: the published one, or else the
    /// content's xxh3-128 hex.
    fn hash(&self) -> Cow<'static, str> {
        self.hash
            .map_or_else(|| Cow::Owned(format!("{:032x}", xxh3_128(self.content))), Cow::Borrowed)
    }

    /// The file name with the content's hash between its stem and extension.
    fn hashed_file_name(&self) -> String {
        let (stem, extension) = self
            .file_name
            .rfind('.')
            .map_or((self.file_name, ""), |dot| self.file_name.split_at(dot));
        format!("{stem}_{}{extension}", self.hash())
    }

    /// Writes the file, as [`Self::write_in`] does, in the folder named after
    /// `prefix` in the system temp dir that only the current user can write
    /// to. The folder is created if missing.
    ///
    /// - On Unix, it's `{temp}/{prefix}-{uid}`, created with mode `0o700`,
    ///   since the temp dir can be shared by every user (`/tmp` on Linux). An
    ///   existing path must be a directory, not a symlink, owned by the
    ///   current user, and not writable by anyone else; otherwise this returns
    ///   an error, so another user can't plant files there.
    /// - On Windows, it's `{temp}\{prefix}`: the temp dir is already the
    ///   user's own.
    pub fn write_in_user_temp_dir(&self, prefix: &str) -> io::Result<PathBuf> {
        self.write_in(&user_dir_in(&env::temp_dir(), prefix)?)
    }

    /// Writes the file in `dir` under its content-addressed name if missing,
    /// and returns its path.
    ///
    /// If it already exists, no I/O beyond the stat is performed: only the
    /// current user can write to `dir`, so the file is the one an earlier call
    /// wrote. `dir` must already exist and be writable only by the current
    /// user, as [`Self::write_in_user_temp_dir`]'s folder is.
    ///
    /// An executable gets mode `0o755` on Unix, and other files the default
    /// mode for new temp files, `0o600`. On Linux, a forked child writes an
    /// executable, so that processes that other threads fork meanwhile can't
    /// hold it open for writing and fail its exec with `ETXTBSY`.
    fn write_in(&self, dir: &Path) -> io::Result<PathBuf> {
        let path = dir.join(self.hashed_file_name());

        // Fast path: the content is assumed correct because the hash is in the
        // filename, so existence is all there is to check. Any stat failure
        // other than not-found (permission denied, I/O error, etc.) propagates.
        if fs::exists(&path)? {
            return Ok(path);
        }

        // Slow path: write to a unique temp file in the same directory, then
        // rename into place atomically. The temp must live in `dir` (not the
        // system temp) so the final rename stays within one filesystem — cross-
        // filesystem rename isn't atomic. `NamedTempFile`'s `Drop` removes the
        // temp on any early return, so we never leak partial files on error.
        #[cfg_attr(not(unix), expect(unused_mut, reason = "only Unix sets the mode"))]
        let mut builder = tempfile::Builder::new();
        #[cfg(unix)]
        if self.executable {
            use std::os::unix::fs::PermissionsExt;
            // `Builder::permissions` sets the mode at open(2) time, so there's
            // no window where the temp exists without the executable bit.
            builder.permissions(fs::Permissions::from_mode(0o755));
        }

        // Linux refuses to exec a file that any process holds open for
        // writing (`ETXTBSY`). A process that another thread forks while this
        // one holds the temp file open inherits the writable descriptor until
        // it execs or exits, so a child writes executables instead: no
        // writable descriptor to the file ever exists in this process.
        #[cfg(target_os = "linux")]
        if self.executable {
            let tmp = builder.make_in(dir, |tmp_path| {
                linux::write_in_child(tmp_path, self.content, run_while_writing)
            })?;
            persist(tmp, &path)?;
            return Ok(path);
        }

        let mut tmp = builder.tempfile_in(dir)?;
        tmp.as_file_mut().write_all(self.content)?;
        run_while_writing();
        persist(tmp, &path)?;
        Ok(path)
    }
}

#[cfg(unix)]
fn user_dir_in(temp_dir: &Path, name: &str) -> io::Result<PathBuf> {
    use std::os::unix::fs::{DirBuilderExt, MetadataExt, PermissionsExt};

    let uid = current_uid();
    let dir = temp_dir.join(format!("{name}-{uid}"));
    match fs::DirBuilder::new().mode(0o700).create(&dir) {
        Err(err) if err.kind() != io::ErrorKind::AlreadyExists => return Err(err),
        _ => {}
    }
    // `symlink_metadata` doesn't follow a symlink, so one planted by another
    // user fails the `is_dir` check instead of redirecting the files.
    let metadata = fs::symlink_metadata(&dir)?;
    if !metadata.is_dir() || metadata.uid() != uid || metadata.permissions().mode() & 0o022 != 0 {
        return Err(io::Error::new(
            io::ErrorKind::PermissionDenied,
            format!("{} isn't a directory that only the current user can write to", dir.display()),
        ));
    }
    Ok(dir)
}

#[cfg(unix)]
fn current_uid() -> libc::uid_t {
    // SAFETY: `geteuid` has no preconditions and always succeeds.
    unsafe { libc::geteuid() }
}

#[cfg(windows)]
fn user_dir_in(temp_dir: &Path, name: &str) -> io::Result<PathBuf> {
    let dir = temp_dir.join(name);
    match fs::create_dir(&dir) {
        Err(err) if err.kind() != io::ErrorKind::AlreadyExists => Err(err),
        _ => Ok(dir),
    }
}

/// Moves the temp file to `path`, unless another process already put the
/// file there.
fn persist<F>(tmp: tempfile::NamedTempFile<F>, path: &Path) -> io::Result<()> {
    // `persist_noclobber` (link+unlink on Unix, MoveFileExW without
    // REPLACE_EXISTING on Windows) fails atomically if the destination
    // already exists — so two racing processes can't clobber each other
    // mid-write, and the loser sees the error below.
    if let Err(err) = tmp.persist_noclobber(path) {
        // If another process won the race and the destination now exists,
        // treat that as success; `err.file` drops here, cleaning up our
        // temp. Otherwise propagate the original error.
        if !fs::exists(path)? {
            return Err(err.error);
        }
    }
    Ok(())
}

#[cfg(test)]
std::thread_local! {
    /// What a test runs in the materializing thread while the artifact's
    /// content is being written, before the file is in place.
    static WHILE_WRITING: std::cell::RefCell<Option<Box<dyn FnOnce()>>> =
        std::cell::RefCell::new(None);
}

/// Runs the test hook set in [`WHILE_WRITING`], if any.
#[cfg(test)]
fn run_while_writing() {
    if let Some(hook) = WHILE_WRITING.with_borrow_mut(Option::take) {
        hook();
    }
}

#[cfg(not(test))]
const fn run_while_writing() {}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn file_is_named_by_the_published_or_computed_hash() {
        let temp = tempfile::tempdir().unwrap();
        let written_name = |file_name, hash| {
            let artifact = Embedded { file_name, content: b"hello", hash, executable: false };
            let path = artifact.write_in(temp.path()).unwrap();
            assert_eq!(fs::read(&path).unwrap(), b"hello");
            path.file_name().unwrap().to_str().unwrap().to_owned()
        };
        assert_eq!(
            written_name("greeting.txt", None),
            "greeting_b5e9c1ad071b3e7fc779cfaa5e523818.txt"
        );
        assert_eq!(written_name("greeting.txt", Some("published")), "greeting_published.txt");
        assert_eq!(written_name("greeting", Some("published")), "greeting_published");
    }

    #[test]
    fn user_dir_is_created_once() {
        let temp = tempfile::tempdir().unwrap();
        let dir = user_dir_in(temp.path(), "artifacts").unwrap();
        assert_eq!(dir.parent(), Some(temp.path()));
        assert!(dir.is_dir());
        assert_eq!(user_dir_in(temp.path(), "artifacts").unwrap(), dir);
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            assert_eq!(fs::metadata(&dir).unwrap().permissions().mode() & 0o777, 0o700);
        }
    }

    #[cfg(unix)]
    #[test]
    fn user_dir_rejects_a_symlink() {
        let temp = tempfile::tempdir().unwrap();
        let elsewhere = tempfile::tempdir().unwrap();
        let link = temp.path().join(format!("artifacts-{}", current_uid()));
        std::os::unix::fs::symlink(elsewhere.path(), link).unwrap();
        let err = user_dir_in(temp.path(), "artifacts").unwrap_err();
        assert_eq!(err.kind(), io::ErrorKind::PermissionDenied);
    }

    #[cfg(unix)]
    #[test]
    fn user_dir_rejects_a_dir_others_can_write_to() {
        use std::os::unix::fs::PermissionsExt;

        let temp = tempfile::tempdir().unwrap();
        let dir = temp.path().join(format!("artifacts-{}", current_uid()));
        fs::create_dir(&dir).unwrap();
        fs::set_permissions(&dir, fs::Permissions::from_mode(0o777)).unwrap();
        let err = user_dir_in(temp.path(), "artifacts").unwrap_err();
        assert_eq!(err.kind(), io::ErrorKind::PermissionDenied);
    }

    /// A process forked while an executable is written, such as by another
    /// thread spawning a command, mustn't keep it from running: Linux fails
    /// the exec with `ETXTBSY` while any process holds the file open for
    /// writing.
    #[cfg(target_os = "linux")]
    #[test]
    fn executable_runs_while_a_process_forked_during_the_write_lives() {
        let temp = tempfile::tempdir().unwrap();
        let script = Embedded {
            file_name: "script",
            content: b"#!/bin/sh\n",
            hash: Some("0"),
            executable: true,
        };

        let mut fds = [0; 2];
        // SAFETY: `fds` has room for both ends of the pipe.
        assert_eq!(unsafe { libc::pipe2(fds.as_mut_ptr(), libc::O_CLOEXEC) }, 0);
        let [read_end, write_end] = fds;
        let forked = std::rc::Rc::new(std::cell::Cell::new(0));
        let forked_in_hook = std::rc::Rc::clone(&forked);
        WHILE_WRITING.set(Some(Box::new(move || {
            // SAFETY: the child only makes async-signal-safe calls, then
            // exits.
            let pid = unsafe { libc::fork() };
            if pid == 0 {
                // SAFETY: both ends are open and `byte` has room for the
                // read. The child holds every descriptor this process has
                // open now until the pipe's last write end closes.
                unsafe {
                    libc::close(write_end);
                    let mut byte = 0_u8;
                    while libc::read(read_end, (&raw mut byte).cast(), 1) < 0
                        && *libc::__errno_location() == libc::EINTR
                    {}
                    libc::_exit(0);
                }
            }
            assert!(pid > 0);
            forked_in_hook.set(pid);
        })));

        let path = script.write_in(temp.path()).unwrap();
        let status = std::process::Command::new(&path).status();
        assert_ne!(forked.get(), 0, "the hook didn't run");

        // SAFETY: the pipe's ends are open, and the child is this process's.
        unsafe {
            libc::close(write_end);
            libc::close(read_end);
            libc::waitpid(forked.get(), std::ptr::null_mut(), 0);
        }
        assert!(status.unwrap().success());
    }
}
