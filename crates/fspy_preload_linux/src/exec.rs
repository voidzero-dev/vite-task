//! Runs a trapped exec through a nested launcher, so the new program is
//! loaded and traced like the first.

use core::ptr::with_exposed_provenance;

use allocator_api2::SliceExt;
use fspy_elf_loader::{
    is_native_executable,
    sigsys::{self, SyscallAction},
};
use fspy_exec::{ExecResolveConfig, RawExec};
use fspy_nostd::{
    CStr, CWD, Error, Fat, Thin,
    fs::{Mode, OFlags, openat},
    io::read,
};
use fspy_nostd_alloc::{CString, pooled_bump};
use fspy_shared::ipc::AccessMode;
use fspy_shared_unix::linux::{LAUNCH_ENV_NAME, Launch, LaunchMode};
use linux_raw_sys::general::{AT_EMPTY_PATH, AT_FDCWD, AT_SYMLINK_NOFOLLOW};
use syscalls::Sysno;

use crate::{launcher::runtime, report};

/// Stands in for a NULL `argv` or `envp`, which Linux takes as empty.
static EMPTY: [usize; 1] = [0];

const fn error(error: Error) -> SyscallAction {
    SyscallAction::Return(-(error.raw_os_error() as isize))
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
    let program = if path.is_empty() {
        if flags & AT_EMPTY_PATH == 0 {
            return SyscallAction::Replay;
        }
        report::fd_path(&bump, dirfd)
    } else if path == b"/proc/self/exe" {
        Some(SliceExt::to_vec_in(sigsys::exe_path().count().as_units(), &bump))
    } else if path.starts_with(b"/") || dirfd == AT_FDCWD {
        Some(SliceExt::to_vec_in(path, &bump))
    } else {
        report::join_at(&bump, dirfd, path)
    };
    // The kernel fails with `EBADF`.
    let Some(program) = program else {
        return SyscallAction::Replay;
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
    if let Err(errno) = exec.resolve(
        |path| report::path_bytes_at(AT_FDCWD, path, AccessMode::Read),
        ExecResolveConfig::search_path_disabled(),
    ) {
        return error(errno);
    }
    report::path_bytes_at(AT_FDCWD, &exec.program, AccessMode::Read);

    // Fail like the kernel for a file it cannot load. The launcher would
    // otherwise fail after the exec, when the program can no longer handle
    // the error.
    let Some(c_program) = CString::<Fat, _>::new_in(&exec.program, &bump) else {
        return error(Error::NOENT);
    };
    let file =
        match openat(CWD, c_program.as_c_str(), OFlags::RDONLY | OFlags::CLOEXEC, Mode::empty()) {
            Ok(file) => file,
            Err(errno) => return error(errno),
        };
    let mut header = [0; 64];
    match read(file.as_fd(), &mut header) {
        Ok(len) if is_native_executable(&header[..len]) => {}
        Ok(_) => return error(Error::NOEXEC),
        Err(errno) => return error(errno),
    }
    drop(file);

    let runtime = runtime();
    let launch = Launch {
        mode: LaunchMode::Nested { sigmask },
        channel: runtime.channel,
        program: c_program.as_c_str().as_thin(),
    }
    .encode_in(&bump);
    exec.envs.push((
        SliceExt::to_vec_in(LAUNCH_ENV_NAME, &bump),
        Some(SliceExt::to_vec_in(launch, &bump)),
    ));
    exec.program = SliceExt::to_vec_in(runtime.launcher, &bump);
    let raw = RawExec::from_exec(exec);
    // SAFETY: `from_exec` built a C string and NULL-terminated arrays of C
    // strings in `bump`, which outlives the call.
    let result = unsafe {
        syscalls::syscall3(
            Sysno::execve,
            raw.prog.expose_provenance(),
            raw.argv.expose_provenance(),
            raw.envp.expose_provenance(),
        )
    };
    match result {
        Ok(_) => unreachable!("execve returned"),
        Err(errno) => SyscallAction::Return(-(errno.into_raw() as isize)),
    }
}
