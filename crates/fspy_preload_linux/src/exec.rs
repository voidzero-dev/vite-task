//! Runs a trapped exec through a nested launcher, so the new program is
//! loaded and traced like the first.

use alloc::vec::Vec;
use core::{alloc::Allocator, mem::MaybeUninit, ptr::with_exposed_provenance};

use fspy_elf_loader::sigsys::{self, Scratch, SyscallAction};
use fspy_exec::{ExecResolveConfig, RawExec};
use fspy_nostd::{BorrowedFd, CStr, CWD, Error, Fat, Thin, fs::readlinkat};
use fspy_nostd_alloc::{CString, pooled_bump, to_vec_in};
use fspy_shared::ipc::AccessMode;
use fspy_shared_unix::linux::{ExecName, LAUNCH_ENV_NAME, Launch, LaunchMode};
use linux_raw_sys::{
    errno::ELOOP,
    general::{AT_EMPTY_PATH, AT_FDCWD, AT_SYMLINK_NOFOLLOW},
};

use crate::{launcher::runtime, report};

/// Stands in for a NULL `argv` or `envp`, which Linux takes as empty.
static EMPTY: [usize; 1] = [0];

const fn error(error: Error) -> SyscallAction {
    SyscallAction::Return(-(error.raw_os_error() as isize))
}

/// Returns the C string that `parts`, which have no NUL, make up, leaked into
/// `allocator`.
pub fn concat_c_str<'a, A: Allocator + 'a>(allocator: A, parts: &[&[u8]]) -> CStr<'a, Thin> {
    let len = parts.iter().map(|part| part.len()).sum::<usize>();
    let mut units = Vec::with_capacity_in(len + 1, allocator);
    for part in parts {
        units.extend_from_slice(part);
    }
    units.push(0);
    CStr::<Fat>::from_units_with_nul(units.leak()).expect("a NUL inside a part").as_thin()
}

/// Handles `execveat(dirfd, path, argv, envp, flags)`; `execve` comes with
/// `AT_FDCWD` and no flags. `sigmask` is the caller's signal mask, which the
/// new program runs with.
///
/// Calls the kernel would reject before reading the program are replayed,
/// so they fail as they would untraced.
///
/// # Safety
///
/// `path` must be NULL or a C string, and `argv` and `envp` NULL or
/// NULL-terminated arrays of C strings.
pub unsafe fn handle(
    dirfd: i32,
    path: usize,
    argv: usize,
    envp: usize,
    flags: u32,
    sigmask: u64,
) -> SyscallAction {
    if path == 0 || flags & !(AT_EMPTY_PATH | AT_SYMLINK_NOFOLLOW) != 0 {
        return SyscallAction::Replay;
    }
    let bump = pooled_bump();
    // SAFETY: the caller passes `path` as a C string.
    let c_path = unsafe { CStr::<Thin>::from_ptr(with_exposed_provenance(path)) };
    let path = c_path.count().as_units();
    // Under `AT_SYMLINK_NOFOLLOW` the kernel fails with `ELOOP` for a symlink,
    // such as `/proc/self/exe`. Only a symlink has a target to read.
    if flags & AT_SYMLINK_NOFOLLOW != 0 && !path.is_empty() {
        // The kernel ignores `dirfd` for an absolute path, even an invalid
        // one.
        let dir = if path.starts_with(b"/") {
            Some(CWD)
        } else {
            // SAFETY: `dirfd` is the descriptor the traced program passed for
            // this exec, and the kernel fails one that is not open with
            // `EBADF`.
            unsafe { BorrowedFd::try_borrow_raw(dirfd) }
        };
        if dir.is_some_and(|dir| readlinkat(dir, c_path, &mut [MaybeUninit::uninit()]).is_ok()) {
            return error(Error::from_raw_os_error(ELOOP.cast_signed()));
        }
    }
    // `None` stands for a call the kernel fails with `EBADF`.
    let Some(program) = (if path.is_empty() {
        if flags & AT_EMPTY_PATH == 0 {
            return SyscallAction::Replay;
        }
        report::fd_path(&bump, dirfd)
    } else if path.starts_with(b"/") || dirfd == AT_FDCWD {
        Some(to_vec_in(path, &bump))
    } else {
        report::join_at(&bump, dirfd, path)
    }) else {
        return SyscallAction::Replay;
    };
    // What the kernel's exec takes the process's name from. It names a
    // relative path `/dev/fd/<dirfd>/<path>`.
    let exec_name = if path.is_empty() {
        let Ok(fd) = u32::try_from(dirfd) else {
            return SyscallAction::Replay;
        };
        ExecName::EmptyPath { fd }
    } else if path.starts_with(b"/") || dirfd == AT_FDCWD {
        ExecName::Path(c_path)
    } else {
        let mut digits = itoa::Buffer::new();
        ExecName::Path(concat_c_str(
            &bump,
            &[b"/dev/fd/", digits.format(dirfd).as_bytes(), b"/", path],
        ))
    };

    let pointer_array = |pointer: usize| {
        if pointer == 0 { EMPTY.as_ptr().cast() } else { with_exposed_provenance(pointer) }
    };
    let raw = RawExec {
        prog: c_path.as_ptr().cast(),
        argv: pointer_array(argv),
        envp: pointer_array(envp),
    };
    // SAFETY: the caller passes `argv` and `envp` as NULL-terminated arrays
    // of C strings.
    let mut exec = unsafe { raw.to_exec(&bump) };
    exec.program = program;
    // Fails as the kernel's exec would, while the program can still handle
    // the error: after the launcher is exec'd it no longer can.
    let file = match exec.resolve(
        |path| report::path_bytes_at(AT_FDCWD, path, AccessMode::Read),
        ExecResolveConfig::search_path_disabled(),
    ) {
        Ok(file) => file,
        Err(errno) => return error(errno),
    };
    let program_fd = u32::try_from(file.as_raw_fd()).expect("a negative descriptor");
    let Some(c_program) = CString::<Fat, _>::new_in(&exec.program, &bump) else {
        return error(Error::NOENT);
    };

    let runtime = runtime();
    let launch = Launch {
        mode: LaunchMode::Nested { sigmask, target_filter: sigsys::target_filter() },
        channel: runtime.channel,
        program: c_program.as_c_str().as_thin(),
        program_fd,
        exec_name,
    }
    .encode_in(&bump);
    drop(c_program);
    exec.envs.push((to_vec_in(LAUNCH_ENV_NAME, &bump), Some(to_vec_in(launch, &bump))));
    exec.program = to_vec_in(runtime.launcher, &bump);
    let raw = RawExec::from_exec(exec);
    // `from_exec` built a C string and NULL-terminated arrays of C strings in
    // `bump`, which the handler keeps until the exec no longer needs them.
    SyscallAction::Exec(sigsys::Exec {
        prog: raw.prog.expose_provenance(),
        argv: raw.argv.expose_provenance(),
        envp: raw.envp.expose_provenance(),
        // The launcher loads the program from the file `resolve` checked.
        fd: file,
        // SAFETY: the bump's chunks go back to the process-wide pool, which
        // any thread may free into from a signal handler.
        scratch: unsafe { Scratch::new(bump) },
    })
}
