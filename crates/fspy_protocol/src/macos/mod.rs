//! How fspy tracks each process on macOS: it adds the preload library to the
//! program's environment, with what the library needs to do the same for the
//! programs that process runs.
//!
//! macOS doesn't load the library into its own programs. fspy runs its own
//! builds of `sh`, `bash` and the tools in [`DARWIN_UTILS_TOOLS`] instead, and
//! fails the exec of any other program that can't be tracked.

mod env;
mod file_actions;
mod injectable;

use core::{alloc::Allocator, fmt, mem::MaybeUninit};

use env::{append_path_env, ensure_env};
pub use file_actions::{ChdirAction, ChdirActions, chdir_actions};
use fspy_exec::{Exec, ExecResolveConfig, absolute};
use fspy_os::{BorrowedFd, CString, CWD, fs::PATH_MAX, to_vec_in};
use injectable::is_injectable;
use wincode::{SchemaRead, SchemaWrite};

use crate::access::AccessChannelConf;

/// Holds the base64 form of an [`Injection`]'s [`Payload`].
const PAYLOAD_ENV_NAME: &[u8] = b"FSPY_PAYLOAD";
const DYLD_INSERT_LIBRARIES: &[u8] = b"DYLD_INSERT_LIBRARIES";

/// What every tracked process needs to know.
#[derive(SchemaWrite, SchemaRead, Clone, Copy)]
pub struct Payload<'a> {
    /// The access channel the process reports to.
    pub channel: AccessChannelConf<'a>,
    /// The preload library.
    pub preload_path: &'a [u8],
    /// Runs in place of the system's `sh` and `bash`.
    pub bash_path: &'a [u8],
    /// Runs in place of the system's tools in [`DARWIN_UTILS_TOOLS`].
    pub darwin_utils_path: &'a [u8],
    /// Whether this macOS version's `posix_spawn_file_actions_t` has the
    /// layout [`chdir_actions`] reads, which the supervisor checks once.
    pub spawn_file_actions_layout_verified: bool,
}

/// Prepares the programs a process runs to be tracked. fspy makes one for the
/// program it spawns, and every tracked process gets the same one from its
/// environment for the programs it runs in turn.
///
/// It only borrows: whoever makes one owns the storage.
pub struct Injection<'a> {
    payload: Payload<'a>,
    /// `payload` as [`PAYLOAD_ENV_NAME`] holds it.
    encoded: &'a [u8],
}

// The preload library keeps one in a static. An allocator kept inside would
// fail this.
const _: () = {
    const fn assert_send_sync<T: Send + Sync>() {}
    assert_send_sync::<Injection<'static>>();
};

/// Why [`Injection::from_env`] failed.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FromEnvError {
    /// The environment has no payload.
    Missing,
    /// The environment's payload can't be decoded.
    Invalid,
}

impl fmt::Display for FromEnvError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Self::Missing => "Environment variable 'FSPY_PAYLOAD' not found",
            Self::Invalid => "Environment variable 'FSPY_PAYLOAD' is invalid",
        })
    }
}

/// Why [`Injection::prepare_exec`] failed.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PrepareExecError {
    /// The exec would fail with this error, or can't be prepared because of it.
    Exec(fspy_os::Error),
    /// The program would run, but macOS doesn't load the preload library into
    /// it, so it would run untracked.
    NotInjectable,
}

impl PrepareExecError {
    /// The error a tracked process gets from the exec.
    ///
    /// A program that can't be tracked fails with `EACCES`, as if the user
    /// wasn't allowed to run it. Callers expect that error from an exec: a shell
    /// exits with 126, and Node.js emits `error` on the child process, where
    /// `EPERM` would make `spawn` throw.
    #[must_use]
    pub const fn os_error(self) -> fspy_os::Error {
        match self {
            Self::Exec(error) => error,
            Self::NotInjectable => fspy_os::Error::ACCES,
        }
    }
}

impl From<fspy_os::Error> for PrepareExecError {
    fn from(error: fspy_os::Error) -> Self {
        Self::Exec(error)
    }
}

impl<'a> Injection<'a> {
    /// Encodes `payload`, leaking the encoded form into `allocator`.
    #[must_use]
    pub fn new<A: Allocator + Clone + 'a>(payload: Payload<'a>, allocator: A) -> Self {
        Self { payload, encoded: crate::codec::encode(&payload, allocator) }
    }

    /// Reads the injection this process was prepared with.
    ///
    /// The result borrows copies leaked into `allocator`, not the environment,
    /// which any `setenv` may move or rewrite.
    ///
    /// # Errors
    ///
    /// Fails if the environment has no valid payload.
    pub fn from_env<A: Allocator + Clone + 'a>(
        mut envs: impl Iterator<Item = fspy_os::env::Entry>,
        allocator: A,
    ) -> Result<Self, FromEnvError> {
        let encoded =
            envs.find_map(|(name, value)| {
                if AsRef::<[u8]>::as_ref(&name) == PAYLOAD_ENV_NAME { value } else { None }
            })
            .ok_or(FromEnvError::Missing)?;
        let encoded = to_vec_in(encoded.as_units(), allocator.clone()).leak();
        let payload =
            crate::codec::decode(encoded, allocator).map_err(|_| FromEnvError::Invalid)?;
        Ok(Self { payload, encoded })
    }

    /// The access channel this process reports to.
    #[must_use]
    pub const fn channel(&self) -> AccessChannelConf<'a> {
        self.payload.channel
    }

    /// Whether [`chdir_actions`] can read this macOS version's
    /// `posix_spawn_file_actions_t`.
    #[must_use]
    pub const fn spawn_file_actions_layout_verified(&self) -> bool {
        self.payload.spawn_file_actions_layout_verified
    }

    /// Resolves `exec` and changes it to run tracked.
    ///
    /// `on_path_read` gets the absolute path of every file resolving reads.
    ///
    /// # Errors
    ///
    /// Fails as the exec would, if it can't run the program, with
    /// [`PrepareExecError::NotInjectable`] if the program can't be tracked, and
    /// with [`Error::INVAL`](fspy_os::Error::INVAL) if the environment already
    /// holds a different payload. When the program can't be tracked, `exec` holds
    /// the one that would run, such as the interpreter of a `#!` script.
    pub fn prepare_exec<A: Allocator + Clone>(
        &self,
        exec: &mut Exec<A>,
        config: ExecResolveConfig<'_>,
        on_path_read: impl FnMut(&[u8]),
    ) -> Result<(), PrepareExecError> {
        let cwd = config.cwd();
        let program_fd = exec.resolve(on_path_read, config)?;

        if !self.replace_program(exec, cwd, program_fd.as_fd())
            && !is_injectable(program_fd.as_fd(), exec.allocator().clone())?
        {
            return Err(PrepareExecError::NotInjectable);
        }
        // Append (don't overwrite) so a user-provided DYLD_INSERT_LIBRARIES
        // keeps working. fspy's shim goes last so user preloads that
        // short-circuit a libc call stay invisible to fspy — what the OS
        // actually executed is what we want to record.
        append_path_env(&mut exec.envs, DYLD_INSERT_LIBRARIES, self.payload.preload_path);
        ensure_env(&mut exec.envs, PAYLOAD_ENV_NAME, self.encoded)?;
        Ok(())
    }

    /// Changes the program of `exec`, already resolved, to one that spawns, and
    /// to fspy's own build if it is the system's `sh`, `bash` or one of
    /// [`DARWIN_UTILS_TOOLS`]. Returns whether fspy's own build runs.
    ///
    /// `cwd` is the open directory the program starts in, or [`CWD`] for the
    /// current one, and `program_fd` is the file [`Exec::resolve`] opened. The
    /// system's programs are recognized by their absolute path.
    fn replace_program<A: Allocator + Clone>(
        &self,
        exec: &mut Exec<A>,
        cwd: BorrowedFd<'_>,
        program_fd: BorrowedFd<'_>,
    ) -> bool {
        let absolute_program = absolute(&exec.program, cwd, exec.allocator().clone());
        if !exec.program.starts_with(b"/") {
            if cwd.as_raw_fd() != CWD.as_raw_fd()
                && let Ok(absolute_program) = &absolute_program
                && absolute_program.len() < PATH_MAX
                && same_file(absolute_program, program_fd, exec.allocator().clone())
            {
                // Some versions of macOS fail a `posix_spawn` with `ENOENT` (even
                // after spawning the child) when it changes the directory and the
                // program is relative (`std::process` avoids this case too). Only
                // rewrite when the absolute path fits in `PATH_MAX` and still
                // reaches the same file; otherwise keep the relative path so a
                // stale `F_GETPATH` (which could name a different file),
                // unreachable parent, or path exceeding `PATH_MAX` doesn't break or
                // misdirect the spawn. Keeping it relative still inherits macOS's
                // relative-path bug on affected OS versions, which is preferable to
                // executing the wrong file or failing with `ENAMETOOLONG`.
                exec.program.clone_from(absolute_program);
            }
            // Otherwise, the exec gets the relative program as it is. Its absolute
            // path may be too long, or lead through a directory this process can't
            // search. Without a slash, though, `posix_spawnp` would look for it in
            // `PATH` again.
            if !exec.program.contains(&b'/') {
                let mut program = to_vec_in(b"./", exec.allocator().clone());
                program.extend_from_slice(&exec.program);
                exec.program = program;
            }
        }
        let program_path = absolute_program.unwrap_or_else(|_| exec.program.clone());
        let Some((parent, file_name)) = split_file_name(&program_path) else {
            return false;
        };
        if !matches!(parent, b"/bin" | b"/usr/bin" | b"/sbin") {
            return false;
        }
        let replacement = match file_name {
            b"sh" | b"bash" => self.payload.bash_path,
            name if DARWIN_UTILS_TOOLS.contains(&name) => self.payload.darwin_utils_path,
            _ => return false,
        };
        exec.program = to_vec_in(replacement, exec.allocator().clone());
        true
    }
}

/// Splits a path into its directory and file name.
///
/// Like [`Path::parent`](std::path::Path::parent), leaves out extra slashes
/// and `.` components between the two.
fn split_file_name(path: &[u8]) -> Option<(&[u8], &[u8])> {
    let slash = path.iter().rposition(|&byte| byte == b'/')?;
    let (mut parent, file_name) = (&path[..slash], &path[slash + 1..]);
    while let Some(rest) = parent.strip_suffix(b"/").or_else(|| parent.strip_suffix(b"/.")) {
        parent = rest;
    }
    Some((parent, file_name))
}

/// Returns whether `path` resolves to the same file as the open descriptor `fd`.
fn same_file<A: Allocator>(path: &[u8], fd: BorrowedFd<'_>, allocator: A) -> bool {
    let Some(path) = CString::new_in(path, allocator) else {
        return false;
    };
    let mut by_path = MaybeUninit::<libc::stat>::zeroed();
    let mut by_fd = MaybeUninit::<libc::stat>::zeroed();
    // SAFETY: `path` is NUL-terminated, `fd` is open, and both `stat` buffers
    // are writable for the duration of the calls.
    unsafe {
        if libc::stat(path.as_c_str().as_ptr().cast(), by_path.as_mut_ptr()) != 0
            || libc::fstat(fd.as_raw_fd(), by_fd.as_mut_ptr()) != 0
        {
            return false;
        }
        let by_path = by_path.assume_init();
        let by_fd = by_fd.assume_init();
        by_path.st_dev == by_fd.st_dev && by_path.st_ino == by_fd.st_ino
    }
}

/// The tools in [darwin-utils](https://github.com/wan9chi/darwin-utils), macOS's
/// own command line tools built from Apple's sources.
#[rustfmt::skip]
pub const DARWIN_UTILS_TOOLS: &[&[u8]] = &[
    b"[", b"awk", b"base64", b"basename", b"bsdtar", b"bzegrep", b"bzfgrep",
    b"bzgrep", b"cat", b"chgrp", b"chmod", b"cksum", b"comm", b"cp", b"csplit",
    b"cut", b"date", b"dd", b"df", b"dirname", b"du", b"echo", b"egrep", b"env",
    b"expand", b"expr", b"false", b"fgrep", b"find", b"fmt", b"fold", b"grep",
    b"groups", b"head", b"hostname", b"id", b"install", b"join", b"kill", b"link",
    b"ln", b"logname", b"ls", b"md5sum", b"mkdir", b"mkfifo", b"mknod", b"mktemp",
    b"more", b"mv", b"nice", b"nl", b"nohup", b"od", b"paste", b"pathchk", b"pr",
    b"printenv", b"printf", b"pwd", b"readlink", b"realpath", b"rm", b"rmdir",
    b"rsync", b"sed", b"seq", b"sha1sum", b"sha224sum", b"sha256sum", b"sha384sum",
    b"sha512sum", b"sleep", b"sort", b"split", b"stat", b"stdbuf", b"stty", b"sum",
    b"sync", b"tail", b"tar", b"tee", b"test", b"touch", b"tr", b"true",
    b"truncate", b"tsort", b"tty", b"uname", b"unexpand", b"uniq", b"unlink",
    b"unzip", b"users", b"wc", b"who", b"whoami", b"xargs", b"yes", b"zegrep",
    b"zfgrep", b"zgrep", b"zip", b"zipinfo",
];

#[cfg(test)]
mod tests {
    use std::{
        alloc::Global,
        fs::{self, File},
        os::{fd::AsRawFd as _, unix::ffi::OsStrExt as _},
    };

    use super::*;
    use crate::access::{AccessChannelConf, IpcStr};

    fn injection() -> Injection<'static> {
        let shm_id: &'static [u8] = Box::leak(
            wincode::serialize(&IpcStr::from_bytes(b"/tmp/fspy")).unwrap().into_boxed_slice(),
        );
        let channel: AccessChannelConf<'static> = wincode::deserialize(shm_id).unwrap();
        Injection::new(
            Payload {
                channel,
                preload_path: b"/tmp/preload.dylib",
                bash_path: b"/tmp/oils",
                darwin_utils_path: b"/tmp/darwin-utils",
                spawn_file_actions_layout_verified: true,
            },
            Global,
        )
    }

    fn exec_with_program(program: &[u8]) -> Exec<Global> {
        Exec { program: program.to_vec(), args: vec![program.to_vec()], envs: Vec::new() }
    }

    #[test]
    fn replaces_or_refuses_the_system_programs() {
        for (program, runs) in [
            (&b"/bin/sh"[..], Some(&b"/tmp/oils"[..])),
            (b"/bin/bash", Some(b"/tmp/oils")),
            (b"/bin//bash", Some(b"/tmp/oils")),
            (b"/bin/./bash", Some(b"/tmp/oils")),
            (b"/bin/cat", Some(b"/tmp/darwin-utils")),
            (b"/usr/bin/env", Some(b"/tmp/darwin-utils")),
            (b"/usr/bin/grep", Some(b"/tmp/darwin-utils")),
            (b"/sbin/sha256sum", Some(b"/tmp/darwin-utils")),
            (b"/bin/zsh", None),
            (b"/usr/bin/git", None),
            (b"/sbin/ping", None),
            (b"/usr/sbin/sysctl", None),
        ] {
            let injection = injection();
            let mut exec = exec_with_program(program);
            let result = injection.prepare_exec(
                &mut exec,
                ExecResolveConfig::search_path_disabled(),
                |_| {},
            );
            if let Some(runs) = runs {
                assert_eq!(result, Ok(()));
                assert_eq!(exec.program, runs);
                assert_eq!(
                    exec.envs,
                    [
                        (b"DYLD_INSERT_LIBRARIES".to_vec(), Some(b"/tmp/preload.dylib".to_vec())),
                        (b"FSPY_PAYLOAD".to_vec(), Some(injection.encoded.to_vec())),
                    ]
                );
            } else {
                assert_eq!(result, Err(PrepareExecError::NotInjectable));
                assert_eq!(exec.program, program);
            }
        }
    }

    #[test]
    fn rewrites_relative_program_when_cwd_changed_and_same_file() {
        let tmp = fspy_test_dir::tempdir().unwrap();
        let dir_path = tmp.path().canonicalize().unwrap();
        let prog_path = dir_path.join("tool");
        fs::write(&prog_path, b"").unwrap();
        let dir = File::open(&dir_path).unwrap();
        let prog = File::open(&prog_path).unwrap();

        let mut exec = exec_with_program(b"./tool");
        // SAFETY: `dir` and `prog` stay open for the call.
        let (cwd, prog_fd) = unsafe {
            (BorrowedFd::borrow_raw(dir.as_raw_fd()), BorrowedFd::borrow_raw(prog.as_raw_fd()))
        };
        assert!(!injection().replace_program(&mut exec, cwd, prog_fd));
        assert_eq!(exec.program, prog_path.as_os_str().as_bytes());
    }

    #[test]
    fn keeps_relative_program_when_parent_is_unreachable() {
        use std::{fs::Permissions, os::unix::fs::PermissionsExt as _};

        // Root bypasses directory search permission checks.
        // SAFETY: `geteuid` has no preconditions.
        if unsafe { libc::geteuid() } == 0 {
            return;
        }

        let tmp = fspy_test_dir::tempdir().unwrap();
        let parent = tmp.path().join("parent");
        let dir_path = parent.join("dir");
        fs::create_dir_all(&dir_path).unwrap();
        let prog_path = dir_path.join("tool");
        fs::write(&prog_path, b"real").unwrap();
        let dir = File::open(&dir_path).unwrap();
        let prog = File::open(&prog_path).unwrap();

        fs::set_permissions(&parent, Permissions::from_mode(0o000)).unwrap();
        let mut exec = exec_with_program(b"./tool");
        // SAFETY: `dir` and `prog` stay open for the call.
        let (cwd, prog_fd) = unsafe {
            (BorrowedFd::borrow_raw(dir.as_raw_fd()), BorrowedFd::borrow_raw(prog.as_raw_fd()))
        };
        let replaced = injection().replace_program(&mut exec, cwd, prog_fd);
        fs::set_permissions(&parent, Permissions::from_mode(0o755)).unwrap();

        assert!(!replaced);
        assert_eq!(exec.program, b"./tool");
    }

    #[test]
    fn keeps_relative_program_when_path_points_to_different_file() {
        let tmp = fspy_test_dir::tempdir().unwrap();
        let dir_path = tmp.path().canonicalize().unwrap();
        let prog_path = dir_path.join("tool");
        let other_path = dir_path.join("other");
        fs::write(&prog_path, b"real").unwrap();
        fs::write(&other_path, b"other").unwrap();
        let dir = File::open(&dir_path).unwrap();
        let prog = File::open(&other_path).unwrap();

        let mut exec = exec_with_program(b"./tool");
        // SAFETY: `dir` and `prog` stay open for the call.
        let (cwd, prog_fd) = unsafe {
            (BorrowedFd::borrow_raw(dir.as_raw_fd()), BorrowedFd::borrow_raw(prog.as_raw_fd()))
        };
        assert!(!injection().replace_program(&mut exec, cwd, prog_fd));
        assert_eq!(exec.program, b"./tool");
    }

    #[test]
    fn keeps_relative_program_when_absolute_would_exceed_path_max() {
        let tmp = fspy_test_dir::tempdir().unwrap();
        let mut dir_path = tmp.path().canonicalize().unwrap();
        while dir_path.as_os_str().len() < PATH_MAX - 100 {
            dir_path.push("d".repeat(80));
        }
        dir_path.push("sub");
        fs::create_dir_all(&dir_path).unwrap();
        let prog_path = dir_path.join("tool");
        fs::write(&prog_path, b"").unwrap();
        let dir = File::open(&dir_path).unwrap();
        let prog = File::open(&prog_path).unwrap();
        // SAFETY: `dir` and `prog` stay open for both checks below.
        let (cwd, prog_fd) = unsafe {
            (BorrowedFd::borrow_raw(dir.as_raw_fd()), BorrowedFd::borrow_raw(prog.as_raw_fd()))
        };

        // `absolute` preserves `..` components, so `../sub/.../tool` resolves
        // to the real `prog_path` while controlling the joined absolute length.
        let short_rel = "../sub/tool";
        let short_abs = absolute(short_rel.as_bytes(), cwd, Global).unwrap();
        assert!(short_abs.len() < PATH_MAX);
        let mut short_exec = exec_with_program(short_rel.as_bytes());
        assert!(!injection().replace_program(&mut short_exec, cwd, prog_fd));
        assert_eq!(short_exec.program, short_abs);

        let repeats = (PATH_MAX - dir_path.as_os_str().len()) / "../sub/".len() + 2;
        let long_rel = format!("{}tool", "../sub/".repeat(repeats));
        let long_abs = absolute(long_rel.as_bytes(), cwd, Global).unwrap();
        assert!(long_abs.len() >= PATH_MAX);
        // Verify the relative path itself resolves to the same file in `cwd`.
        let long_rel_c = CString::new_in(long_rel.as_bytes(), Global).unwrap();
        let mut rel_stat = MaybeUninit::<libc::stat>::zeroed();
        // SAFETY: `cwd` is open, `long_rel_c` is NUL-terminated, `rel_stat` is writable.
        let stat_res = unsafe {
            libc::fstatat(
                cwd.as_raw_fd(),
                long_rel_c.as_c_str().as_ptr().cast(),
                rel_stat.as_mut_ptr(),
                0,
            )
        };
        assert_eq!(stat_res, 0);

        let mut long_exec = exec_with_program(long_rel.as_bytes());
        assert!(!injection().replace_program(&mut long_exec, cwd, prog_fd));
        assert_eq!(long_exec.program, long_rel.as_bytes());
    }

    #[test]
    fn prepends_dot_slash_for_bare_program_when_not_rewritten() {
        let tmp = fspy_test_dir::tempdir().unwrap();
        let prog_path = tmp.path().join("tool");
        fs::write(&prog_path, b"").unwrap();
        let prog = File::open(&prog_path).unwrap();

        let mut exec = exec_with_program(b"tool");
        // SAFETY: `prog` stays open for the call.
        let prog_fd = unsafe { BorrowedFd::borrow_raw(prog.as_raw_fd()) };
        assert!(!injection().replace_program(&mut exec, CWD, prog_fd));
        assert_eq!(exec.program, b"./tool");
    }
}
