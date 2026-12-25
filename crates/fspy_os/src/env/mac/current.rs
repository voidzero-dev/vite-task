use super::thin::{ThinArgs, ThinEnvs, args as thin_args, envs as thin_envs};
use crate::{CStr, Fat, Result, env::Entry};

/// Where the process's arguments and environment are in memory. Returned by
/// [`current`].
pub struct Current {
    args: ThinArgs,
    envs: ThinEnvs,
}

impl Current {
    /// Iterates over the arguments, starting with `argv[0]`.
    #[must_use]
    pub fn args(&self) -> FatArgs {
        FatArgs { inner: self.args.clone() }
    }

    /// Iterates over the environment variables.
    #[must_use]
    pub fn envs(&self) -> FatEnvs {
        FatEnvs { inner: self.envs.clone() }
    }
}

/// An iterator over the process's arguments. Returned by [`Current::args`].
pub struct FatArgs {
    inner: ThinArgs,
}

impl Iterator for FatArgs {
    type Item = CStr<'static, Fat>;

    fn next(&mut self) -> Option<Self::Item> {
        self.inner.next().map(CStr::count)
    }
}

/// An iterator over the process's environment variables. Returned by
/// [`Current::envs`].
pub struct FatEnvs {
    inner: ThinEnvs,
}

impl Iterator for FatEnvs {
    type Item = Entry;

    fn next(&mut self) -> Option<Self::Item> {
        self.inner.next().map(|(name, value)| (name, value.map(CStr::count)))
    }
}

/// Finds the process's arguments and environment.
///
/// # Errors
///
/// This never fails on macOS. It returns a [`Result`] to have the same signature
/// as on Linux.
///
/// # Safety
///
/// As long as the result or any string from it is in use, the arguments and
/// environment must not change. In particular, nothing may call `setenv`,
/// `putenv` or `unsetenv`.
#[expect(
    clippy::unnecessary_wraps,
    reason = "the return type deliberately matches Linux's fallible current() API"
)]
pub unsafe fn current() -> Result<Current> {
    // SAFETY: the caller accepts both thin iterators' validity requirements.
    let args = unsafe { thin_args() };
    // SAFETY: as above for the environment iterator.
    let envs = unsafe { thin_envs() };
    Ok(Current { args, envs })
}

#[cfg(test)]
mod tests {
    use bstr::ByteSlice as _;

    use super::*;

    #[test]
    fn current_has_portable_fat_iterators() {
        // SAFETY: this test does not mutate the argument or environment arrays
        // while their snapshot or borrowed entries are live.
        let current = unsafe { current().unwrap() };

        let argv_zero = current.args().next().unwrap();
        assert_eq!(argv_zero.as_units(), std::env::args_os().next().unwrap().as_encoded_bytes());

        let path = current.envs().find(|(name, _)| name.as_bytes() == b"PATH").unwrap().1.unwrap();
        assert_eq!(path.as_units(), std::env::var_os("PATH").unwrap().as_encoded_bytes());
    }
}
