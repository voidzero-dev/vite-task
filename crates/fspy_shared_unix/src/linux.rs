//! Linux exec resolution and bootstrap serialization shared between `fspy` and
//! `fspy_preload_linux`.

use allocator_api2::{alloc::Allocator, vec::Vec};
use bitflags::bitflags;
use bstr::BStr;
use fspy_nostd::{
    BorrowedFd, CStr, CWD, Error, OwnedFd, RawFd, Result, Thin,
    fs::{
        AccessFlags, Mode, OFlags, faccessat, fcntl_dupfd_cloexec, fcntl_is_cloexec, fstat, openat,
    },
};
use fspy_nostd_alloc::{
    CString,
    fs::{fd_path, format_proc_thread_self_fd, resolve_path_at},
};
use fspy_shared::ipc::{IpcStr, channel::ChannelConf};
use wincode::{SchemaRead, SchemaWrite};

use crate::{
    codec::{decode_b64, encode_b64},
    nostd_exec::{
        Exec,
        open::{open_executable, pread_header},
        shebang::{
            LINUX_MAX_LINE_LEN, LINUX_MAX_RECURSION, ParseShebangOptions, apply_shebang,
            parse_shebang_bytes,
        },
        to_vec_in,
    },
};

/// Environment variable carrying the base64-encoded [`Bootstrap`].
///
/// Passed from `fspy` (or a parent `fspy_preload_linux` process) into a fresh
/// `fspy_preload_linux` image, and stripped before entering the target.
pub const BOOTSTRAP_ENV_NAME: &str = "__FSPY_BOOTSTRAP";

bitflags! {
    /// Flags accepted by Linux `execveat(2)` and [`resolve_exec`].
    #[derive(Clone, Copy, Debug, Eq, PartialEq)]
    pub struct ExecAtFlags: u32 {
        /// Execute the file referred to by `dirfd` when `exec.program` is empty.
        const EMPTY_PATH = linux_raw_sys::general::AT_EMPTY_PATH;
        /// Refuse to follow a trailing symbolic link on the initial lookup.
        const SYMLINK_NOFOLLOW = linux_raw_sys::general::AT_SYMLINK_NOFOLLOW;
    }
}

/// Output of [`resolve_exec`].
///
/// Contains the open final binary descriptor and the original execution name
/// for `AT_EXECFN`.
pub struct ResolvedExec<A: Allocator> {
    pub file: OwnedFd,
    pub execfn: Vec<u8, A>,
}

/// What the freshly exec'd `fspy_preload_linux` binary should load and run.
#[derive(Debug, SchemaWrite, SchemaRead)]
pub enum Target<'a> {
    /// Initial spawn from `fspy`: `fspy_preload_linux` performs [`resolve_exec`]
    /// and ELF validation itself, reporting the result errno (or `0`) over
    /// `error_pipe_fd`.
    Unresolved { path: &'a IpcStr, error_pipe_fd: RawFd },
    /// Child `execve`/`execveat` handed off as the already-validated open
    /// descriptor, so the new image loads the exact file the call resolved.
    /// `sigmask` is the calling thread's virtualized signal mask prior to exec,
    /// and `sigsys_ignored` records whether virtualized `SIGSYS` was `SIG_IGN`.
    ResolvedFd { fd: RawFd, execfn: &'a IpcStr, sigmask: u64, sigsys_ignored: bool },
}

/// Bootstrap configuration passed into `fspy_preload_linux` via
/// [`BOOTSTRAP_ENV_NAME`].
#[derive(Debug, SchemaWrite, SchemaRead)]
pub struct Bootstrap<'a> {
    pub ipc_channel_conf: ChannelConf<'a>,
    pub preload_path: &'a IpcStr,
    pub target: Target<'a>,
}

// Seals the view-only design: every borrowed field points into leaked storage.
const _: () = {
    const fn assert_send_sync<T: Send + Sync>() {}
    assert_send_sync::<Bootstrap<'static>>();
};

/// Serializes `bootstrap` into its unpadded base64 representation, leaked into
/// `allocator`.
///
/// # Panics
///
/// Panics if serialization or base64 encoding fails, which cannot happen for a
/// valid [`Bootstrap`].
#[must_use]
pub fn encode_bootstrap<'a, A: Allocator + Clone + 'a>(
    bootstrap: &Bootstrap<'_>,
    allocator: A,
) -> &'a str {
    encode_b64(bootstrap, allocator)
}

impl<'a> Bootstrap<'a> {
    /// Decodes the [`Bootstrap`] stored in [`BOOTSTRAP_ENV_NAME`] from `envs`,
    /// leaking decoded backing bytes into `allocator`.
    ///
    /// # Panics
    ///
    /// Panics when [`BOOTSTRAP_ENV_NAME`] is missing, malformed base64, or
    /// fails deserialization.
    #[must_use]
    pub fn from_env<A: Allocator + Clone + 'a>(envs: &[CStr<'_, Thin>], allocator: A) -> Self {
        let prefix = BOOTSTRAP_ENV_NAME.as_bytes();
        let encoded = envs
            .iter()
            .find_map(|entry| {
                let bytes = entry.count().as_units();
                bytes.strip_prefix(prefix).and_then(|rest| rest.strip_prefix(b"="))
            })
            .expect("environment variable '__FSPY_BOOTSTRAP' not found");

        decode_b64(encoded, allocator).expect("invalid '__FSPY_BOOTSTRAP' payload")
    }
}

/// Ensures [`BOOTSTRAP_ENV_NAME`] is set to `encoded` on `envs`, overwriting
/// and deduplicating any existing entries.
///
/// # Errors
///
/// Returns [`Error::NOMEM`] if storage cannot be allocated.
pub fn ensure_bootstrap_env<A: Allocator + Clone>(
    envs: &mut Vec<crate::Env<A>, A>,
    encoded: &str,
) -> Result<()> {
    crate::nostd_exec::ensure_env(envs, BOOTSTRAP_ENV_NAME.as_bytes(), encoded.as_bytes())
}

/// Resolves a Linux `execve`/`execveat` target through optional `AT_EMPTY_PATH`
/// handling and recursive `#!` shebang expansion, reporting every read path via
/// `on_path_read`.
///
/// `on_path_read` gets `None` for a file it opened whose path can't be
/// resolved, for example under a working directory longer than `PATH_MAX`.
///
/// On success, `exec.program` and `exec.args` reflect the final binary, and
/// [`ResolvedExec::file`] holds an open `O_CLOEXEC` descriptor to that binary
/// ready for ELF validation or loading.
///
/// # Errors
///
/// Returns Linux-compatible `errno` values:
/// - [`Error::NOENT`] for an empty pathname without [`ExecAtFlags::EMPTY_PATH`],
///   missing files, or `FD_CLOEXEC` script descriptors under `AT_EMPTY_PATH`.
/// - [`Error::BADF`] for an invalid or missing `dirfd`.
/// - [`Error::ACCES`] for non-regular files or files lacking execute permission.
/// - [`Error::LOOP`] for `AT_SYMLINK_NOFOLLOW` on a symlink or exceeding
///   `LINUX_MAX_RECURSION` (`5`) `#!` hops.
/// - [`Error::NOEXEC`] for malformed `#!` lines.
/// - [`Error::NOMEM`] if allocation fails.
pub fn resolve_exec<A: Allocator + Clone>(
    exec: &mut Exec<A>,
    dirfd: Option<BorrowedFd<'_>>,
    flags: ExecAtFlags,
    mut on_path_read: impl FnMut(Option<&BStr>),
) -> Result<ResolvedExec<A>> {
    let allocator = exec.allocator().clone();
    let mut peek_buf = [0u8; LINUX_MAX_LINE_LEN];

    let (execfn, mut depth, mut cur_dirfd, mut cur_nofollow) = if exec.program.is_empty() {
        if !flags.contains(ExecAtFlags::EMPTY_PATH) {
            return Err(Error::NOENT);
        }
        match resolve_empty_path(exec, dirfd, &mut peek_buf, &mut on_path_read)? {
            EmptyPathStep::Resolved(resolved) => return Ok(resolved),
            EmptyPathStep::Shebang { execfn } => (execfn, 1usize, Some(CWD), false),
        }
    } else {
        // Linux `fs/exec.c` (`do_execveat_common`) formats `AT_EXECFN` as
        // `/dev/fd/<dirfd>/<program>` for non-`AT_FDCWD` relative `execveat`.
        let execfn = if !exec.program.starts_with(b"/")
            && let Some(fd) = dirfd
            && fd.as_raw_fd() != CWD.as_raw_fd()
            && let Ok(raw_fd) = u32::try_from(fd.as_raw_fd())
        {
            format_dev_fd_rel(raw_fd, &exec.program, allocator.clone())
        } else {
            to_vec_in(&exec.program, allocator.clone())
        };
        (execfn, 0usize, dirfd, flags.contains(ExecAtFlags::SYMLINK_NOFOLLOW))
    };

    loop {
        if exec.program.is_empty() {
            return Err(Error::NOENT);
        }
        let is_abs = exec.program.starts_with(b"/");
        let c_path = bytes_to_cstring(&exec.program, allocator.clone())?;

        // Resolve absolute path for `on_path_read` and final-hop normalization.
        // Tolerate `getcwd` failures (e.g. deleted cwd) so relative execs can
        // still fall back to fd-backed handoff, matching kernel behavior.
        let abs_path =
            resolve_path_at(&allocator, cur_dirfd, c_path.as_c_str().as_thin()).ok().flatten();
        if let Some(resolved) = abs_path {
            on_path_read(Some(BStr::new(resolved.as_units())));
        }

        let open_dirfd = if is_abs { CWD } else { cur_dirfd.ok_or(Error::BADF)? };
        let file = open_executable(open_dirfd, c_path.as_c_str().as_thin(), cur_nofollow)?;
        if abs_path.is_none() {
            // The file exists and is read, but its path is unknown.
            on_path_read(None);
        }
        let n = pread_header(file.as_fd(), &mut peek_buf)?;

        if let Some(shebang) =
            parse_shebang_bytes(&peek_buf[..n], ParseShebangOptions::linux(), allocator.clone())?
        {
            // Matches Linux `alloc_bprm` + `binfmt_script`: a script reached through
            // a relative path under an `FD_CLOEXEC` `dirfd` is inaccessible to the
            // interpreter as `/dev/fd/<dirfd>/<path>`, so exec fails with `ENOENT`.
            if !is_abs
                && let Some(d) = cur_dirfd
                && d.as_raw_fd() != CWD.as_raw_fd()
                && fcntl_is_cloexec(d)?
            {
                return Err(Error::NOENT);
            }
            depth += 1;
            if depth > LINUX_MAX_RECURSION {
                return Err(Error::LOOP);
            }
            drop(file);

            // Preserve relative path as `script_arg` when relative to CWD (matching
            // kernel `execve`), or substitute the resolved absolute path for
            // non-CWD `dirfd`. We intentionally keep the resolved absolute path
            // rather than `/dev/fd/<dirfd>/<rel>` here because `send_path` filters
            // `/dev/*` paths, so switching to `/dev/fd/...` would drop sibling-file
            // tracking via `dirname "$0"`.
            let script_arg =
                if is_abs || cur_dirfd.is_some_and(|d| d.as_raw_fd() == CWD.as_raw_fd()) {
                    to_vec_in(&exec.program, allocator.clone())
                } else if let Some(resolved) = abs_path {
                    to_vec_in(resolved.as_units(), allocator.clone())
                } else {
                    to_vec_in(&exec.program, allocator.clone())
                };

            apply_shebang(exec, shebang, script_arg);
            cur_dirfd = Some(CWD);
            cur_nofollow = false;
            continue;
        }

        return Ok(ResolvedExec { file, execfn });
    }
}

enum EmptyPathStep<A: Allocator> {
    Resolved(ResolvedExec<A>),
    Shebang { execfn: Vec<u8, A> },
}

fn resolve_empty_path<A: Allocator + Clone>(
    exec: &mut Exec<A>,
    dirfd: Option<BorrowedFd<'_>>,
    peek_buf: &mut [u8; LINUX_MAX_LINE_LEN],
    on_path_read: &mut impl FnMut(Option<&BStr>),
) -> Result<EmptyPathStep<A>> {
    let allocator = exec.allocator().clone();
    let Some(fd) = dirfd else {
        return Err(Error::BADF);
    };
    // Match Linux `execveat(AT_FDCWD, "", ..., AT_EMPTY_PATH)`: `AT_FDCWD`
    // refers to the current working directory (not a regular file), so fail
    // with `EACCES` rather than passing `AT_FDCWD` to `fstat` (`EBADF`).
    if fd.as_raw_fd() == CWD.as_raw_fd() {
        return Err(Error::ACCES);
    }
    let stat = fstat(fd)?;
    // An `O_PATH | O_NOFOLLOW` descriptor of a symlink fails like the
    // symlink itself would under `AT_SYMLINK_NOFOLLOW`.
    if stat.is_symlink() {
        return Err(Error::LOOP);
    }
    if !stat.is_regular_file() {
        return Err(Error::ACCES);
    }
    let raw_fd = u32::try_from(fd.as_raw_fd()).map_err(|_| Error::BADF)?;
    let mut proc_buf = [0u8; 32];
    let proc_fd = format_proc_thread_self_fd(&mut proc_buf, raw_fd);
    faccessat(CWD, proc_fd, AccessFlags::X_OK)?;

    // `fd` is open (`fstat` succeeded), so a missing path means it is unknown.
    on_path_read(fd_path(allocator.clone(), fd)?.as_ref().map(|p| BStr::new(p.as_units())));

    let (file, n) = match pread_header(fd, peek_buf) {
        Ok(n) => (fcntl_dupfd_cloexec(fd, 0)?, n),
        Err(Error::BADF) => {
            // `fd` may have been opened with `O_PATH`; reopen read-only via `/proc/thread-self/fd`.
            let reopened = openat(
                CWD,
                proc_fd,
                OFlags::RDONLY | OFlags::CLOEXEC | OFlags::NONBLOCK,
                Mode::empty(),
            )?;
            let n = pread_header(reopened.as_fd(), peek_buf)?;
            (reopened, n)
        }
        Err(err) => return Err(err),
    };

    // Match Linux `fs/exec.c` (`do_execveat_common`): `AT_EMPTY_PATH` always
    // sets `AT_EXECFN` to `/dev/fd/<raw_fd>` for both binaries and `#!` scripts.
    let execfn = format_dev_fd(raw_fd, allocator.clone());

    let Some(shebang) =
        parse_shebang_bytes(&peek_buf[..n], ParseShebangOptions::linux(), allocator.clone())?
    else {
        return Ok(EmptyPathStep::Resolved(ResolvedExec { file, execfn }));
    };

    // Matches Linux `binfmt_script`: an `FD_CLOEXEC` script fd cannot be
    // passed to the interpreter as `/dev/fd/<fd>`.
    if fcntl_is_cloexec(fd)? {
        return Err(Error::NOENT);
    }

    // The interpreter opens `/dev/fd/<raw_fd>` itself, which reopens the
    // file even when `fd` was opened with `O_PATH`.
    drop(file);
    let script_arg = format_dev_fd(raw_fd, allocator);
    apply_shebang(exec, shebang, script_arg);
    Ok(EmptyPathStep::Shebang { execfn })
}

/// Copies `bytes` into a NUL-terminated [`CString`], rejecting interior NULs
/// with [`Error::NOENT`].
fn bytes_to_cstring<A: Allocator>(
    bytes: &[u8],
    allocator: A,
) -> Result<CString<fspy_nostd::Fat, A>> {
    let mut owned = Vec::new_in(allocator);
    owned.try_reserve_exact(bytes.len() + 1).map_err(|_| Error::NOMEM)?;
    owned.extend_from_slice(bytes);
    owned.push(0);
    CString::from_vec_with_nul(owned).ok_or(Error::NOENT)
}

fn format_dev_fd<A: Allocator>(fd: u32, allocator: A) -> Vec<u8, A> {
    let mut buf = [0u8; 32];
    let proc_fd = format_proc_thread_self_fd(&mut buf, fd).count().as_units();
    let digits = proc_fd.strip_prefix(b"/proc/thread-self/fd/").unwrap_or(proc_fd);
    let mut out = Vec::with_capacity_in(b"/dev/fd/".len() + digits.len(), allocator);
    out.extend_from_slice(b"/dev/fd/");
    out.extend_from_slice(digits);
    out
}

fn format_dev_fd_rel<A: Allocator>(fd: u32, rel: &[u8], allocator: A) -> Vec<u8, A> {
    let mut buf = [0u8; 32];
    let proc_fd = format_proc_thread_self_fd(&mut buf, fd).count().as_units();
    let digits = proc_fd.strip_prefix(b"/proc/thread-self/fd/").unwrap_or(proc_fd);
    let mut out =
        Vec::with_capacity_in(b"/dev/fd/".len() + digits.len() + 1 + rel.len(), allocator);
    out.extend_from_slice(b"/dev/fd/");
    out.extend_from_slice(digits);
    out.push(b'/');
    out.extend_from_slice(rel);
    out
}

#[cfg(all(test, target_os = "linux"))]
mod tests {
    use std::{
        fs::{self, File, Permissions},
        os::unix::{
            ffi::OsStrExt as _,
            fs::{PermissionsExt as _, symlink},
            io::AsRawFd as _,
        },
        path::Path,
    };

    use allocator_api2::alloc::Global;
    use fspy_nostd::fs::fcntl_dupfd;
    use fspy_shared::ipc::channel::channel;

    use super::*;

    fn write_exec(path: &Path, content: &[u8]) {
        fs::write(path, content).unwrap();
        fs::set_permissions(path, Permissions::from_mode(0o755)).unwrap();
    }

    fn make_exec(prog: &[u8], args: &[&[u8]]) -> Exec<Global> {
        let mut a = Vec::new_in(Global);
        for arg in args {
            a.push(to_vec_in(arg, Global));
        }
        Exec { program: to_vec_in(prog, Global), args: a, envs: Vec::new_in(Global) }
    }

    #[test]
    fn bootstrap_round_trips_all_target_variants() {
        let receiver = channel(1 << 30, Global).unwrap();
        let preload = IpcStr::from_bytes(b"/tmp/fspy_preload");
        let target_path = IpcStr::from_bytes(b"/usr/bin/env");
        let execfn = IpcStr::from_bytes(b"env");

        let cases = [
            Target::Unresolved { path: target_path, error_pipe_fd: 7 },
            Target::ResolvedFd { fd: 9, execfn, sigmask: 0x5678, sigsys_ignored: true },
        ];

        for target in cases {
            let bump = fspy_nostd_alloc::pooled_bump();
            let bootstrap =
                Bootstrap { ipc_channel_conf: receiver.conf(), preload_path: preload, target };
            let encoded = encode_bootstrap(&bootstrap, &bump);

            let mut env_bytes = std::vec::Vec::new();
            env_bytes.extend_from_slice(BOOTSTRAP_ENV_NAME.as_bytes());
            env_bytes.push(b'=');
            env_bytes.extend_from_slice(encoded.as_bytes());
            env_bytes.push(0);
            let other = b"PATH=/usr/bin\0";
            // SAFETY: both slices are NUL-terminated for the duration of `from_env`.
            let envs = unsafe {
                [CStr::<Thin>::from_ptr(other.as_ptr()), CStr::<Thin>::from_ptr(env_bytes.as_ptr())]
            };

            let decoded = Bootstrap::from_env(&envs, &bump);
            assert_eq!(decoded.preload_path.as_bytes(), b"/tmp/fspy_preload");
            match (&bootstrap.target, &decoded.target) {
                (
                    Target::Unresolved { path: p1, error_pipe_fd: f1 },
                    Target::Unresolved { path: p2, error_pipe_fd: f2 },
                ) => {
                    assert_eq!(p1.as_bytes(), p2.as_bytes());
                    assert_eq!(f1, f2);
                }
                (
                    Target::ResolvedFd { fd: f1, execfn: e1, sigmask: m1, sigsys_ignored: i1 },
                    Target::ResolvedFd { fd: f2, execfn: e2, sigmask: m2, sigsys_ignored: i2 },
                ) => {
                    assert_eq!(f1, f2);
                    assert_eq!(e1.as_bytes(), e2.as_bytes());
                    assert_eq!(m1, m2);
                    assert_eq!(i1, i2);
                }
                _ => panic!("mismatched target variant"),
            }
        }
    }

    #[test]
    fn resolve_exec_handles_chained_shebangs_and_loop_limit() {
        let dir = tempfile::tempdir().unwrap();
        let bin = dir.path().join("bin");
        write_exec(&bin, b"\x7fELFnot-a-script");

        // Chain of 5 shebangs -> bin (allowed: depth 5 <= LINUX_MAX_RECURSION).
        let s5 = dir.path().join("s5");
        let s4 = dir.path().join("s4");
        let s3 = dir.path().join("s3");
        let s2 = dir.path().join("s2");
        let s1 = dir.path().join("s1");
        let s0 = dir.path().join("s0");
        write_exec(&s5, format!("#!{} a5\n", bin.display()).as_bytes());
        write_exec(&s4, format!("#!{} a4\n", s5.display()).as_bytes());
        write_exec(&s3, format!("#!{} a3\n", s4.display()).as_bytes());
        write_exec(&s2, format!("#!{} a2\n", s3.display()).as_bytes());
        write_exec(&s1, format!("#!{} a1\n", s2.display()).as_bytes());
        write_exec(&s0, format!("#!{} a0\n", s1.display()).as_bytes());

        let mut seen = std::vec::Vec::new();
        let mut exec = make_exec(s1.as_os_str().as_bytes(), &[b"orig0", b"user"]);
        let resolved = resolve_exec(&mut exec, Some(CWD), ExecAtFlags::empty(), |p| {
            seen.push(p.unwrap().to_vec());
        })
        .unwrap();
        assert_eq!(resolved.execfn.as_slice(), s1.as_os_str().as_bytes());
        assert_eq!(exec.program.as_slice(), bin.as_os_str().as_bytes());
        assert_eq!(seen.len(), 6);

        // Chain of 6 shebangs exceeds LINUX_MAX_RECURSION -> ELOOP.
        let mut exec = make_exec(s0.as_os_str().as_bytes(), &[b"orig0"]);
        let err = resolve_exec(&mut exec, Some(CWD), ExecAtFlags::empty(), |_| {}).err().unwrap();
        assert_eq!(err, Error::LOOP);
    }

    #[test]
    fn resolve_exec_handles_empty_path_and_nofollow() {
        let dir = tempfile::tempdir().unwrap();
        let bin = dir.path().join("bin");
        write_exec(&bin, b"\x7fELFdummy");
        let link = dir.path().join("link");
        symlink(&bin, &link).unwrap();

        // Empty path without EMPTY_PATH -> ENOENT without reading anything.
        let mut reads = 0usize;
        let mut exec = make_exec(b"", &[]);
        assert_eq!(
            resolve_exec(&mut exec, Some(CWD), ExecAtFlags::empty(), |_| reads += 1).err(),
            Some(Error::NOENT)
        );
        assert_eq!(reads, 0);

        // `AT_EMPTY_PATH` with `AT_FDCWD` refers to the current directory -> EACCES.
        let mut exec = make_exec(b"", &[]);
        assert_eq!(
            resolve_exec(&mut exec, Some(CWD), ExecAtFlags::EMPTY_PATH, |_| reads += 1).err(),
            Some(Error::ACCES)
        );
        assert_eq!(reads, 0);

        // SYMLINK_NOFOLLOW on symlink -> ELOOP.
        let mut exec = make_exec(link.as_os_str().as_bytes(), &[b"link"]);
        assert_eq!(
            resolve_exec(&mut exec, Some(CWD), ExecAtFlags::SYMLINK_NOFOLLOW, |_| {}).err(),
            Some(Error::LOOP)
        );

        // AT_EMPTY_PATH on open executable fd resolves.
        let file = File::open(&bin).unwrap();
        // SAFETY: `file` remains open for the call.
        let fd = unsafe { BorrowedFd::borrow_raw(file.as_raw_fd()) };
        let mut exec = make_exec(b"", &[b"bin"]);
        assert!(resolve_exec(&mut exec, Some(fd), ExecAtFlags::EMPTY_PATH, |_| {}).is_ok());

        // AT_EMPTY_PATH on CLOEXEC shebang script -> ENOENT.
        let script = dir.path().join("script.sh");
        write_exec(&script, format!("#!{}\n", bin.display()).as_bytes());
        let script_file = File::open(&script).unwrap(); // Rust opens with O_CLOEXEC.
        // SAFETY: `script_file` remains open for the call.
        let script_fd = unsafe { BorrowedFd::borrow_raw(script_file.as_raw_fd()) };
        let mut exec = make_exec(b"", &[]);
        assert_eq!(
            resolve_exec(&mut exec, Some(script_fd), ExecAtFlags::EMPTY_PATH, |_| {}).err(),
            Some(Error::NOENT)
        );

        // Relative shebang script under a CLOEXEC non-CWD dirfd -> ENOENT; under
        // a non-CLOEXEC dirfd it resolves.
        let dir_file = File::open(dir.path()).unwrap(); // Rust opens with O_CLOEXEC.
        // SAFETY: `dir_file` remains open for the call.
        let cloexec_dirfd = unsafe { BorrowedFd::borrow_raw(dir_file.as_raw_fd()) };
        let mut exec = make_exec(b"script.sh", &[b"script.sh"]);
        assert_eq!(
            resolve_exec(&mut exec, Some(cloexec_dirfd), ExecAtFlags::empty(), |_| {}).err(),
            Some(Error::NOENT)
        );
        let plain_dirfd = fcntl_dupfd(cloexec_dirfd, 3).unwrap();
        let mut exec = make_exec(b"script.sh", &[b"script.sh"]);
        assert!(
            resolve_exec(&mut exec, Some(plain_dirfd.as_fd()), ExecAtFlags::empty(), |_| {})
                .is_ok()
        );

        // AT_EMPTY_PATH on a non-CLOEXEC O_PATH shebang script passes
        // `/dev/fd/<fd>` to the interpreter.
        // Open directly via `openat(O_PATH)` because Rust's `OpenOptions::custom_flags`
        // masks off `O_ACCMODE`, which on musl includes `O_PATH` (`O_SEARCH`).
        let script_c = bytes_to_cstring(script.as_os_str().as_bytes(), Global).unwrap();
        let o_path_owned = openat(
            CWD,
            script_c.as_c_str().as_thin(),
            OFlags::from_bits_retain(linux_raw_sys::general::O_PATH),
            Mode::empty(),
        )
        .unwrap();
        let mut exec = make_exec(b"", &[]);
        let resolved =
            resolve_exec(&mut exec, Some(o_path_owned.as_fd()), ExecAtFlags::EMPTY_PATH, |_| {})
                .unwrap();
        // The interpreter reopens `/dev/fd/<fd>` itself, which works for an
        // `O_PATH` descriptor too, so no duplicate is needed.
        let expected_dev_fd = format!("/dev/fd/{}", o_path_owned.as_raw_fd());
        assert_eq!(exec.args.last().unwrap().as_slice(), expected_dev_fd.as_bytes());

        // `AT_EMPTY_PATH` on an `O_PATH | O_NOFOLLOW` descriptor of a symlink
        // -> ELOOP, with or without `AT_SYMLINK_NOFOLLOW`; a directory -> EACCES.
        let script_link = dir.path().join("script_link");
        symlink(&script, &script_link).unwrap();
        let link_c = bytes_to_cstring(script_link.as_os_str().as_bytes(), Global).unwrap();
        let link_fd = openat(
            CWD,
            link_c.as_c_str().as_thin(),
            OFlags::from_bits_retain(
                linux_raw_sys::general::O_PATH | linux_raw_sys::general::O_NOFOLLOW,
            ),
            Mode::empty(),
        )
        .unwrap();
        for flags in
            [ExecAtFlags::EMPTY_PATH, ExecAtFlags::EMPTY_PATH | ExecAtFlags::SYMLINK_NOFOLLOW]
        {
            let mut exec = make_exec(b"", &[]);
            assert_eq!(
                resolve_exec(&mut exec, Some(link_fd.as_fd()), flags, |_| {}).err(),
                Some(Error::LOOP)
            );
        }
        let dir_file = File::open(dir.path()).unwrap();
        // SAFETY: `dir_file` remains open for the call.
        let dir_fd = unsafe { BorrowedFd::borrow_raw(dir_file.as_raw_fd()) };
        let mut exec = make_exec(b"", &[]);
        assert_eq!(
            resolve_exec(&mut exec, Some(dir_fd), ExecAtFlags::EMPTY_PATH, |_| {}).err(),
            Some(Error::ACCES)
        );
        assert_eq!(
            resolved.execfn.as_slice(),
            format!("/dev/fd/{}", o_path_owned.as_raw_fd()).as_bytes()
        );
    }

    #[test]
    fn resolve_exec_formats_execfn_matching_linux_kernel() {
        let dir = tempfile::tempdir().unwrap();
        let bin = dir.path().join("bin");
        write_exec(&bin, b"\x7fELFdummy");
        let script = dir.path().join("script.sh");
        write_exec(&script, format!("#!{}\n", bin.display()).as_bytes());

        // 1. `AT_EMPTY_PATH` on ELF binary -> `/dev/fd/<fd>`, while `on_path_read`
        //    still receives the resolved file path.
        let bin_file = File::open(&bin).unwrap();
        // SAFETY: `bin_file` stays open for the call.
        let bin_fd = unsafe { BorrowedFd::borrow_raw(bin_file.as_raw_fd()) };
        let mut seen = std::vec::Vec::new();
        let mut exec = make_exec(b"", &[b"bin"]);
        let resolved = resolve_exec(&mut exec, Some(bin_fd), ExecAtFlags::EMPTY_PATH, |p| {
            seen.push(p.unwrap().to_vec());
        })
        .unwrap();
        assert_eq!(
            resolved.execfn.as_slice(),
            format!("/dev/fd/{}", bin_file.as_raw_fd()).as_bytes()
        );
        assert!(seen.iter().any(|p| p.as_slice() == bin.as_os_str().as_bytes()));

        // 2. `AT_EMPTY_PATH` on non-CLOEXEC `#!` script -> `/dev/fd/<fd>`.
        let script_c = bytes_to_cstring(script.as_os_str().as_bytes(), Global).unwrap();
        let script_owned =
            openat(CWD, script_c.as_c_str().as_thin(), OFlags::RDONLY, Mode::empty()).unwrap();
        let mut exec = make_exec(b"", &[b"script"]);
        let resolved =
            resolve_exec(&mut exec, Some(script_owned.as_fd()), ExecAtFlags::EMPTY_PATH, |_| {})
                .unwrap();
        assert_eq!(
            resolved.execfn.as_slice(),
            format!("/dev/fd/{}", script_owned.as_raw_fd()).as_bytes()
        );

        // 3. Relative path with real `dirfd` -> `/dev/fd/<dirfd>/<rel>` (both binary & script).
        //    The `dirfd` is non-`CLOEXEC` so the script stays reachable after exec.
        let dir_file = File::open(dir.path()).unwrap();
        // SAFETY: `dir_file` stays open for the call.
        let dir_owned =
            fcntl_dupfd(unsafe { BorrowedFd::borrow_raw(dir_file.as_raw_fd()) }, 3).unwrap();
        let dir_fd = dir_owned.as_fd();
        let mut exec = make_exec(b"bin", &[b"bin"]);
        let resolved = resolve_exec(&mut exec, Some(dir_fd), ExecAtFlags::empty(), |_| {}).unwrap();
        assert_eq!(
            resolved.execfn.as_slice(),
            format!("/dev/fd/{}/bin", dir_fd.as_raw_fd()).as_bytes()
        );

        let mut exec = make_exec(b"script.sh", &[b"script.sh"]);
        let resolved = resolve_exec(&mut exec, Some(dir_fd), ExecAtFlags::empty(), |_| {}).unwrap();
        assert_eq!(
            resolved.execfn.as_slice(),
            format!("/dev/fd/{}/script.sh", dir_fd.as_raw_fd()).as_bytes()
        );

        // 4. Absolute path (even with real `dirfd`) preserves `exec.program`.
        let mut exec = make_exec(bin.as_os_str().as_bytes(), &[b"bin"]);
        let resolved = resolve_exec(&mut exec, Some(dir_fd), ExecAtFlags::empty(), |_| {}).unwrap();
        assert_eq!(resolved.execfn.as_slice(), bin.as_os_str().as_bytes());

        // 5. `AT_FDCWD` with relative path preserves `exec.program`.
        let mut exec = make_exec(bin.as_os_str().as_bytes(), &[b"bin"]);
        let resolved = resolve_exec(&mut exec, Some(CWD), ExecAtFlags::empty(), |_| {}).unwrap();
        assert_eq!(resolved.execfn.as_slice(), bin.as_os_str().as_bytes());
    }
}
