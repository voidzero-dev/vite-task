use core::mem::replace;

use allocator_api2::{alloc::Allocator, vec::Vec};
use bstr::ByteSlice;
use fspy_nostd::{
    BorrowedFd, CWD, Error, Fat, Result,
    fs::{AccessFlags, Mode, OFlags, faccessat, openat},
    io::read,
};
use fspy_nostd_alloc::CString;

use crate::{
    shebang::{ParseShebangOptions, parse_shebang},
    which::which,
};

/// The `PATH` that libc's exec family searches when `PATH` is unset:
/// macOS's `_PATH_DEFPATH`.
#[cfg(target_os = "macos")]
const DEFAULT_PATH: &[u8] = b"/usr/bin:/bin";

/// How [`Exec::resolve`] finds the program.
#[derive(Debug, Clone, Copy)]
pub struct ExecResolveConfig<'a> {
    /// The colon-separated directories to search for a program without `/`;
    /// `None` runs it relative to the current directory.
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
        Self { search_path: None, shebang_options: ParseShebangOptions::default(), cwd: CWD }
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

fn peek_executable<A: Allocator>(
    cwd: BorrowedFd<'_>,
    path: &[u8],
    buf: &mut [u8],
    allocator: A,
) -> Result<usize> {
    let path = c_path(path, allocator)?;
    faccessat(cwd, path.as_c_str(), AccessFlags::X_OK)?;
    let fd = openat(cwd, path.as_c_str(), OFlags::RDONLY | OFlags::CLOEXEC, Mode::empty())?;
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
    /// arguments.
    ///
    /// `on_path_read` receives every path read, ending with the program that
    /// runs, including when the exec then fails because of that program's
    /// contents.
    ///
    /// # Errors
    ///
    /// Returns the errno the exec call would return, for example:
    /// - the program is empty, or is not found in PATH (`ENOENT`);
    /// - the program cannot be accessed or read (`EACCES`, `EISDIR`, `EIO`);
    /// - the shebang line is malformed (`ENOEXEC`);
    /// - on Linux, the program is not an ELF image the launcher can load, or
    ///   its program headers or `PT_INTERP` are malformed (`ENOEXEC`);
    /// - on Linux, its ELF interpreter cannot be opened for exec (`ENOENT`,
    ///   `EACCES`, ...) or is not a native ELF file (`ELIBBAD`).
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
        if let Some(search_path) = config.search_path {
            self.program = which(
                self.program.as_bstr(),
                search_path.as_bstr(),
                |path| {
                    on_path_read(path);
                    access_executable(config.cwd, path, self.allocator().clone())
                },
                self.allocator().clone(),
            )?;
        }

        self.parse_shebang(&mut on_path_read, config.cwd, config.shebang_options)?;
        on_path_read(&self.program);

        // fspy's launcher, not the kernel, loads the program, so the kernel
        // never checks it. Fail here as the kernel's ELF loader would.
        #[cfg(any(target_os = "linux", target_os = "none"))]
        crate::elf::check(config.cwd, &self.program, self.allocator().clone())?;

        Ok(())
    }

    fn parse_shebang(
        &mut self,
        mut on_path_read: impl FnMut(&[u8]),
        cwd: BorrowedFd<'_>,
        options: ParseShebangOptions,
    ) -> Result<()> {
        if let Some(shebang) = parse_shebang(
            |path, buf| {
                on_path_read(path);
                peek_executable(cwd, path, buf, self.allocator().clone())
            },
            &self.program,
            options,
            self.allocator().clone(),
        )? {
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
        Ok(())
    }
}
