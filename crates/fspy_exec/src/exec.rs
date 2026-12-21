use alloc::vec::Vec;
use core::{alloc::Allocator, mem::replace};

use fspy_nostd::{
    BorrowedFd, CWD, Error, Fat, Result,
    fs::{AccessFlags, Mode, OFlags, faccessat, fstat, openat},
    io::read,
};
use fspy_nostd_alloc::CString;

use crate::shebang::{ParseShebangOptions, Shebang, parse_shebang};
#[cfg(target_os = "macos")]
use crate::which::which;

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

fn access_executable<A: Allocator>(cwd: BorrowedFd<'_>, path: &[u8], allocator: A) -> Result<()> {
    faccessat(cwd, c_path(path, allocator)?.as_c_str(), AccessFlags::X_OK)
}

/// Checks `path` as exec checks the program, then reads its first bytes
/// into `buf`.
fn peek_executable<A: Allocator>(
    cwd: BorrowedFd<'_>,
    path: &[u8],
    buf: &mut [u8],
    allocator: A,
) -> Result<usize> {
    let path = c_path(path, allocator)?;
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
    let mut total_read_size = 0;
    loop {
        let read_size = read(fd.as_fd(), &mut buf[total_read_size..])?;
        if read_size == 0 {
            break;
        }
        total_read_size += read_size;
    }
    Ok(total_read_size)
}

/// Does what the exec of `program` does before it runs, without a `PATH`
/// search, and returns its `#!` line if it is a script.
///
/// `on_path_read` receives every path read, ending with the program that
/// runs: `program`, or the interpreter of a script.
fn resolve_program<A: Allocator + Clone>(
    program: &[u8],
    on_path_read: &mut impl FnMut(&[u8]),
    config: &ExecResolveConfig<'_>,
    allocator: &A,
) -> Result<Option<Shebang<A>>> {
    let shebang = parse_shebang(
        |path, buf| {
            on_path_read(path);
            peek_executable(config.cwd, path, buf, allocator.clone())
        },
        program,
        config.shebang_options,
        allocator.clone(),
    )?;
    let runs = shebang.as_ref().map_or(program, |shebang| &shebang.interpreter);
    on_path_read(runs);
    if shebang.is_some() {
        // The kernel needs exec permission on the interpreter too.
        access_executable(config.cwd, runs, allocator.clone())?;
    }

    // fspy's launcher, not the kernel, loads the program, so the kernel
    // never checks it. Fail here as the kernel's ELF loader would.
    #[cfg(any(target_os = "linux", target_os = "none"))]
    crate::elf::check(config.cwd, runs, allocator.clone())?;

    Ok(shebang)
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
    /// `on_path_read` receives every path read, ending with the program that
    /// runs, including when the exec then fails because of that program's
    /// contents. A `PATH` search reports what each candidate it tries reads.
    ///
    /// # Errors
    ///
    /// Returns the errno the exec call would return, for example:
    /// - the program is empty, or is not found in PATH (`ENOENT`);
    /// - the program cannot be accessed or read, or is not a regular file
    ///   (`EACCES`, `EIO`);
    /// - the shebang line is malformed (`ENOEXEC`);
    /// - the `#!` interpreter is missing or not executable (`ENOENT`,
    ///   `EACCES`, ...);
    /// - on Linux, the program is not an ELF image the launcher can load, or
    ///   its program headers or `PT_INTERP` cannot be read (`ENOEXEC`);
    /// - on Linux, its ELF interpreter is missing or not executable (`ENOENT`,
    ///   `EACCES`, ...).
    pub fn resolve(
        &mut self,
        mut on_path_read: impl FnMut(&[u8]),
        config: ExecResolveConfig,
    ) -> Result<()> {
        // execve and libc's PATH search both fail an empty program with
        // ENOENT before looking anything up, so nothing is read.
        if self.program.is_empty() {
            return Err(Error::NOENT);
        }
        let allocator = self.allocator().clone();
        #[cfg(target_os = "macos")]
        if let Some(search_path) = config.search_path {
            // Each candidate gets the whole exec resolution, so the search
            // moves on exactly where libc's would after the exec failed.
            let (program, shebang) = which(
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
            if let Some(shebang) = shebang {
                self.run_with_interpreter(shebang);
            }
            return Ok(());
        }
        if let Some(shebang) =
            resolve_program(&self.program, &mut on_path_read, &config, &allocator)?
        {
            self.run_with_interpreter(shebang);
        }
        Ok(())
    }

    /// Makes `self` run its program, a script, with the interpreter from
    /// its `#!` line, as the kernel does.
    fn run_with_interpreter(&mut self, shebang: Shebang<A>) {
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
