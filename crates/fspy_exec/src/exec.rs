use core::mem::replace;

use allocator_api2::{alloc::Allocator, vec::Vec};
use bstr::ByteSlice;
use fspy_nostd::{
    CWD, Error, Fat, Result,
    fs::{AccessFlags, Mode, OFlags, faccessat, openat},
    io::read,
};
use fspy_nostd_alloc::CString;

use crate::{
    shebang::{ParseShebangOptions, parse_shebang},
    which::which,
};

/// The `PATH` that libc's exec family searches when `PATH` is unset:
/// glibc's `_CS_PATH`.
#[cfg(not(any(target_os = "macos", target_env = "musl")))]
const DEFAULT_PATH: &[u8] = b"/bin:/usr/bin";
/// The `PATH` that libc's exec family searches when `PATH` is unset:
/// macOS's `_PATH_DEFPATH`.
#[cfg(target_os = "macos")]
const DEFAULT_PATH: &[u8] = b"/usr/bin:/bin";
/// The `PATH` that libc's exec family searches when `PATH` is unset:
/// <https://github.com/kraj/musl/blob/1b06420abdf46f7d06ab4067e7c51b8b63731852/src/process/execvp.c#L21>
#[cfg(target_env = "musl")]
const DEFAULT_PATH: &[u8] = b"/usr/local/bin:/bin:/usr/bin";

/// How [`Exec::resolve`] finds the program.
#[derive(Debug, Clone, Copy)]
pub struct ExecResolveConfig<'a> {
    /// The colon-separated directories to search for a program without `/`;
    /// `None` runs it relative to the current directory.
    search_path: Option<&'a [u8]>,
    shebang_options: ParseShebangOptions,
}

impl<'a> ExecResolveConfig<'a> {
    /// `execve`: runs the program as given.
    #[must_use]
    pub fn search_path_disabled() -> Self {
        Self { search_path: None, shebang_options: ParseShebangOptions::default() }
    }

    /// `execvp`, `execlp`, `execvpe`, `posix_spawnp`: searches `path_env`,
    /// the caller's `PATH`, or libc's default when it is unset (`None`).
    #[must_use]
    pub fn search_path_enabled(path_env: Option<&'a [u8]>) -> Self {
        Self {
            search_path: Some(path_env.unwrap_or(DEFAULT_PATH)),
            shebang_options: ParseShebangOptions::default(),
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
fn c_path<A: Allocator>(path: &[u8], allocator: A) -> Result<CString<Fat, A>> {
    CString::new_in(path, allocator).ok_or(Error::INVAL)
}

fn access_executable<A: Allocator>(path: &[u8], allocator: A) -> Result<()> {
    faccessat(CWD, c_path(path, allocator)?.as_c_str(), AccessFlags::X_OK)
}

fn peek_executable<A: Allocator>(path: &[u8], buf: &mut [u8], allocator: A) -> Result<usize> {
    let path = c_path(path, allocator)?;
    faccessat(CWD, path.as_c_str(), AccessFlags::X_OK)?;
    let fd = openat(CWD, path.as_c_str(), OFlags::RDONLY | OFlags::CLOEXEC, Mode::empty())?;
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

    /// Resolve the program path according to exec family semantics
    ///
    /// This method replicates the behavior of execve/execvp/execvP/execvpe for program resolution,
    /// including PATH searching and shebang handling.
    ///
    /// # Returns
    ///
    /// * `Ok(())` if resolution succeeds and `self` is updated with resolved paths
    /// * `Err(Error)` with appropriate errno, like the exec function would return
    ///
    /// # Errors
    ///
    /// Returns an error if:
    /// - The program is empty, or is not found in PATH (`ENOENT`)
    /// - The program file cannot be accessed or read (`EACCES`, `EISDIR`, `EIO`)
    /// - Shebang parsing fails due to I/O errors (`EIO`)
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
                    access_executable(path, self.allocator().clone())
                },
                self.allocator().clone(),
            )?;
        }

        self.parse_shebang(on_path_read, config.shebang_options)?;

        Ok(())
    }

    fn parse_shebang(
        &mut self,
        mut on_path_read: impl FnMut(&[u8]),
        options: ParseShebangOptions,
    ) -> Result<()> {
        if let Some(shebang) = parse_shebang(
            |path, buf| {
                on_path_read(path);
                peek_executable(path, buf, self.allocator().clone())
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
