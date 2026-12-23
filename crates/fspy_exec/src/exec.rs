use alloc::vec::Vec;
use core::{alloc::Allocator, mem::replace};

#[cfg(target_os = "macos")]
use fspy_nostd::fs::fgetattrlist_user_access;
use fspy_nostd::{
    BorrowedFd, CWD, Error, Fat, OwnedFd, Result,
    fs::{AccessFlags, Mode, OFlags, faccessat, fstat, openat},
    io::pread,
};
use fspy_nostd_alloc::CString;

#[cfg(target_os = "macos")]
use crate::which::which;
use crate::{
    absolute,
    shebang::{ParseShebangOptions, Shebang, parse_shebang},
};

#[cfg(test)]
mod tests;

/// The `PATH` that libc's exec family searches when `PATH` is unset:
/// macOS's `_PATH_DEFPATH`.
#[cfg(target_os = "macos")]
const DEFAULT_PATH: &[u8] = b"/usr/bin:/bin";

/// How [`Exec::resolve`] finds the program.
#[derive(Debug, Clone, Copy)]
pub struct ExecResolveConfig<'a> {
    /// The colon-separated directories to search for a program without `/`;
    /// `None` runs it relative to the current directory.
    #[cfg(target_os = "macos")]
    search_path: Option<&'a [u8]>,
    shebang_options: ParseShebangOptions,
    /// The working directory of the process that execs, which relative
    /// paths resolve in.
    cwd: BorrowedFd<'a>,
}

impl<'a> ExecResolveConfig<'a> {
    /// `execve`: runs the program as given.
    #[must_use]
    pub fn search_path_disabled() -> Self {
        Self {
            #[cfg(target_os = "macos")]
            search_path: None,
            shebang_options: ParseShebangOptions::default(),
            cwd: CWD,
        }
    }

    /// Resolves relative paths in `cwd`, the working directory the exec runs
    /// in, rather than this process's: the program, a relative `#!`
    /// interpreter, and on Linux a relative ELF interpreter.
    #[must_use]
    pub const fn with_cwd(self, cwd: BorrowedFd<'a>) -> Self {
        Self { cwd, ..self }
    }

    /// The directory relative paths resolve in.
    #[must_use]
    pub const fn cwd(&self) -> BorrowedFd<'a> {
        self.cwd
    }
}

/// Only the macOS preload intercepts libc's `PATH`-searching exec functions.
/// On Linux, fspy traps the `execve` system call, after libc has searched
/// `PATH`.
#[cfg(target_os = "macos")]
impl<'a> ExecResolveConfig<'a> {
    /// `execvp`, `execlp`, `execvpe`, `posix_spawnp`: searches `path_env`,
    /// the caller's `PATH`, or libc's default when it is unset (`None`).
    #[must_use]
    pub fn search_path_enabled(path_env: Option<&'a [u8]>) -> Self {
        Self {
            search_path: Some(path_env.unwrap_or(DEFAULT_PATH)),
            shebang_options: ParseShebangOptions::default(),
            cwd: CWD,
        }
    }
}

/// An environment entry: (name, value). value is None when the entry in
/// environ doesn't contain a `=` character.
pub type Env<A> = (Vec<u8, A>, Option<Vec<u8, A>>);

/// An exec call's program, arguments and environment.
///
/// The strings live in `A`, so the preload can keep them in the
/// interception's bump rather than libc's heap: exec may run in the child of
/// `fork()`, where malloc's lock may be held by a thread that no longer
/// exists.
#[derive(Debug)]
pub struct Exec<A: Allocator> {
    pub program: Vec<u8, A>,
    pub args: Vec<Vec<u8, A>, A>,
    pub envs: Vec<Env<A>, A>,
}

/// Copies `path` into `allocator` as a C string.
///
/// Fails with `EINVAL` if `path` contains a NUL.
pub fn c_path<A: Allocator>(path: &[u8], allocator: A) -> Result<CString<Fat, A>> {
    CString::new_in(path, allocator).ok_or(Error::INVAL)
}

/// Fails with `EACCES` unless the file open at `fd` may be executed,
/// counting ACLs and `noexec` mounts as exec does. It checks the open file,
/// not what its path leads to by now.
#[cfg(any(target_os = "linux", target_os = "none"))]
fn check_executable<A: Allocator + Clone>(fd: BorrowedFd<'_>, allocator: A) -> Result<()> {
    // `/proc/thread-self/fd/<fd>` leads to the open file itself, wherever
    // its path now leads. `thread-self`, not `self`: a thread may have a
    // descriptor table of its own.
    let mut path = Vec::new_in(allocator.clone());
    path.extend_from_slice(b"/proc/thread-self/fd/");
    path.extend_from_slice(itoa::Buffer::new().format(fd.as_raw_fd()).as_bytes());
    faccessat(CWD, c_path(&path, allocator)?.as_c_str(), AccessFlags::X_OK)
}

/// Fails with `EACCES` unless the file open at `fd` may be executed,
/// counting ACLs and `noexec` mounts as exec does. It checks the open file,
/// not what its path leads to by now.
#[cfg(target_os = "macos")]
fn check_executable<A: Allocator + Clone>(fd: BorrowedFd<'_>, _allocator: A) -> Result<()> {
    if fgetattrlist_user_access(fd)?.contains(AccessFlags::X_OK) {
        Ok(())
    } else {
        Err(Error::ACCES)
    }
}

/// Opens `path`, a file an exec runs, and checks it as exec does.
fn open_executable<A: Allocator + Clone>(
    cwd: BorrowedFd<'_>,
    path: &[u8],
    allocator: A,
) -> Result<OwnedFd> {
    let path = c_path(path, allocator.clone())?;
    // Exec fails a file it may not run with `EACCES` without opening it: a
    // socket fails no other way, a device's driver doesn't open, a FIFO's
    // writer doesn't wake. The path may lead to another file by the open, so
    // the open file is checked again below.
    faccessat(cwd, path.as_c_str(), AccessFlags::X_OK)?;
    // `NONBLOCK` keeps a FIFO from blocking the open until a writer comes.
    let fd = openat(
        cwd,
        path.as_c_str(),
        OFlags::RDONLY | OFlags::CLOEXEC | OFlags::NONBLOCK,
        Mode::empty(),
    )?;
    // Exec fails a directory or other file that is not regular with
    // `EACCES`, without waiting on a FIFO.
    if !fstat(fd.as_fd())?.is_file {
        return Err(Error::ACCES);
    }
    check_executable(fd.as_fd(), allocator)?;
    Ok(fd)
}

/// Fills `buf` from the start of the file open at `fd`, or reads the whole
/// file if it is shorter, and returns how many bytes it read.
fn read_start(fd: BorrowedFd<'_>, buf: &mut [u8]) -> Result<usize> {
    let mut total_read_size = 0;
    while total_read_size < buf.len() {
        let read_size = pread(fd, &mut buf[total_read_size..], total_read_size as u64)?;
        if read_size == 0 {
            break;
        }
        total_read_size += read_size;
    }
    Ok(total_read_size)
}

/// What exec makes of a file it runs.
enum Executable<A: Allocator> {
    /// A `#!` script, whose interpreter runs in its place.
    Script(Shebang<A>),
    /// A file that runs itself. On Linux, an ELF image the launcher loads.
    Binary,
}

/// Reads the file open at `fd`, which an exec runs, as the exec reads it,
/// and fails as the exec would because of its contents.
///
/// On Linux, a file that is not a script must be an ELF image that the
/// kernel's ELF loader would accept and the launcher loads, with an ELF
/// interpreter that exists and is executable. On macOS, any file that is not
/// a script passes.
fn parse_executable<A: Allocator + Clone>(
    fd: BorrowedFd<'_>,
    config: &ExecResolveConfig<'_>,
    allocator: &A,
) -> Result<Executable<A>> {
    let mut buf = Vec::new_in(allocator.clone());
    buf.resize(config.shebang_options.max_line_len, 0);
    let len = read_start(fd, &mut buf)?;
    if let Some(shebang) = parse_shebang(&buf[..len], config.shebang_options, allocator.clone())? {
        return Ok(Executable::Script(shebang));
    }
    // fspy's launcher, not the kernel, loads the program, so the kernel
    // never checks it. Fail here as the kernel's ELF loader would.
    #[cfg(any(target_os = "linux", target_os = "none"))]
    crate::elf::check(config.cwd, fd, allocator.clone())?;
    Ok(Executable::Binary)
}

/// How many `#!` interpreters one exec follows on Linux: `exec_binprm`
/// handles at most six files, the program and five interpreters, and fails
/// with `ELOOP` when a sixth interpreter would run.
#[cfg(any(target_os = "linux", target_os = "none"))]
const MAX_INTERPRETERS: usize = 5;

/// Does what the exec of `program` does before it runs, without a `PATH`
/// search, and returns the `#!` lines it follows, in order (none when
/// `program` is a binary), with the open file that runs.
///
/// Like the kernel, it checks every file the exec runs the same way:
/// `program`, then the interpreter of each script it meets, until a file
/// is not a script. It opens each file once, and reads both its `#!` line
/// and, on Linux, its ELF headers from that one descriptor.
///
/// `on_path_read` receives every path read, ending with the file that runs.
fn resolve_program<A: Allocator + Clone>(
    program: &[u8],
    on_path_read: &mut impl FnMut(&[u8]),
    config: &ExecResolveConfig<'_>,
    allocator: &A,
) -> Result<(Vec<Shebang<A>, A>, OwnedFd)> {
    let mut shebangs: Vec<Shebang<A>, A> = Vec::new_in(allocator.clone());
    loop {
        let file = shebangs.last().map_or(program, |shebang| &shebang.interpreter);
        on_path_read(file);
        let fd = open_executable(config.cwd, file, allocator.clone())?;
        // The kernel opens the interpreter before it fails with `ELOOP`.
        #[cfg(any(target_os = "linux", target_os = "none"))]
        if shebangs.len() > MAX_INTERPRETERS {
            return Err(Error::LOOP);
        }
        let Executable::Script(shebang) = parse_executable(fd.as_fd(), config, allocator)? else {
            return Ok((shebangs, fd));
        };
        // XNU runs no interpreter that is itself a script: its `#!` handler
        // refuses a second script (`exec_shell_imgact`), and no other
        // handler takes it.
        #[cfg(target_os = "macos")]
        if !shebangs.is_empty() {
            return Err(Error::NOEXEC);
        }
        shebangs.push(shebang);
    }
}

impl<A: Allocator + Clone> Exec<A> {
    /// The allocator the strings live in.
    pub fn allocator(&self) -> &A {
        self.args.allocator()
    }

    /// Resolves the program the way the exec call would, and fails with the
    /// errno the exec call would return.
    ///
    /// Replicates `execve` on Linux, up to the kernel's point of no return,
    /// and libc's exec family and `posix_spawn` on macOS, including their
    /// `PATH` search and shebang handling. See the crate's README for the
    /// scope. Afterwards `self` holds the program that runs and its
    /// arguments; on failure it is unchanged.
    ///
    /// Returns the program that runs, open for reading and close-on-exec: the
    /// file every check read. On Linux the launcher loads the program from
    /// it rather than opening the path again, which may name another file
    /// by then.
    ///
    /// `on_path_read` receives every path read, made [`absolute`], ending with
    /// the program that runs, including when the exec then fails because of
    /// that program's contents. A `PATH` search reports what each candidate it
    /// tries reads. The exec doesn't need the path of the directory it runs in,
    /// so when that can't be read, relative paths are left out.
    ///
    /// # Errors
    ///
    /// Returns the errno the exec call would return, for example:
    /// - the program is empty, or is not found in PATH (`ENOENT`);
    /// - the program cannot be accessed or read, or is not a regular file
    ///   (`EACCES`, `EIO`);
    /// - the shebang line is malformed (`ENOEXEC`);
    /// - a `#!` interpreter fails like the program would, or on macOS is
    ///   itself a script (`ENOEXEC`), or on Linux would run after six scripts
    ///   in a row (`ELOOP`);
    /// - on Linux, the program is not an ELF image the launcher can load, or
    ///   its program headers or `PT_INTERP` cannot be read (`ENOEXEC`);
    /// - on Linux, its ELF interpreter is missing or not executable (`ENOENT`,
    ///   `EACCES`, ...).
    pub fn resolve(
        &mut self,
        mut on_path_read: impl FnMut(&[u8]),
        config: ExecResolveConfig,
    ) -> Result<OwnedFd> {
        // execve and libc's PATH search both fail an empty program with
        // ENOENT before looking anything up, so nothing is read.
        if self.program.is_empty() {
            return Err(Error::NOENT);
        }
        let allocator = self.allocator().clone();
        let mut on_path_read = |path: &[u8]| {
            if path.starts_with(b"/") {
                on_path_read(path);
            } else if let Ok(path) = absolute(path, config.cwd, allocator.clone()) {
                on_path_read(&path);
            }
        };
        #[cfg(target_os = "macos")]
        if let Some(search_path) = config.search_path {
            // Each candidate gets the whole exec resolution, so the search
            // moves on exactly where libc's would after the exec failed.
            let (program, (shebangs, file)) = which(
                &self.program,
                search_path,
                |candidate| resolve_program(candidate, &mut on_path_read, &config, &allocator),
                |candidate| {
                    c_path(candidate, allocator.clone()).is_ok_and(|path| {
                        faccessat(config.cwd, path.as_c_str(), AccessFlags::empty()).is_ok()
                    })
                },
                allocator.clone(),
            )?;
            self.program = program;
            self.run_with_interpreters(shebangs);
            return Ok(file);
        }
        let (shebangs, file) =
            resolve_program(&self.program, &mut on_path_read, &config, &allocator)?;
        self.run_with_interpreters(shebangs);
        Ok(file)
    }

    /// Makes `self` run the interpreters from the `#!` lines in turn, as
    /// the kernel does: each takes the place of the program, which becomes
    /// its first argument after the `#!` line's.
    fn run_with_interpreters(&mut self, shebangs: Vec<Shebang<A>, A>) {
        for shebang in shebangs {
            // Not `Vec::splice`, whose drop collects into the global
            // allocator, which this crate never uses.
            let allocator = self.allocator().clone();
            let mut old_args = replace(&mut self.args, Vec::new_in(allocator)).into_iter();
            old_args.next();
            self.args.reserve(old_args.len() + shebang.arguments.len() + 2);
            self.args.push(shebang.interpreter.clone());
            self.args.extend(shebang.arguments);
            self.args.push(replace(&mut self.program, shebang.interpreter));
            self.args.extend(old_args);
        }
    }
}
