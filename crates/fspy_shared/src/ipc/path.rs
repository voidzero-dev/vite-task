use core::{fmt::Debug, mem::MaybeUninit};
#[cfg(unix)]
use std::ffi::OsStr;
#[cfg(unix)]
use std::os::unix::ffi::OsStrExt as _;
#[cfg(not(target_os = "none"))]
use std::path::{PathBuf, StripPrefixError};

use bytemuck::TransparentWrapper;
use fspy_ipc_str::IpcStr;
use wincode::{
    SchemaRead, SchemaWrite,
    config::Config,
    error::{ReadResult, WriteResult},
    io::{Reader, Writer},
};

/// An opaque path type used in [`super::PathAccess`].
///
/// On Windows, tracked paths are NT Object Manager paths (`\??` prefix),
/// whose raw data is not meaningful for direct consumption. The only way
/// to use the path is through [`strip_path_prefix`](Path::strip_path_prefix)
/// or [`clean_and_strip_path_prefix`](Path::clean_and_strip_path_prefix),
/// which normalize platform differences and extract a workspace-relative path.
#[derive(TransparentWrapper, PartialEq, Eq)]
#[repr(transparent)]
pub struct Path {
    inner: IpcStr,
}

// Manual impl: wincode derive requires Sized, but Path wraps unsized IpcStr.
// SAFETY: Delegates to `IpcStr`'s SchemaWrite impl, preserving its invariants.
unsafe impl<C: Config> SchemaWrite<C> for Path {
    type Src = Self;

    fn size_of(src: &Self::Src) -> WriteResult<usize> {
        <IpcStr as SchemaWrite<C>>::size_of(&src.inner)
    }

    fn write(writer: impl Writer, src: &Self::Src) -> WriteResult<()> {
        <IpcStr as SchemaWrite<C>>::write(writer, &src.inner)
    }
}

// SAFETY: Delegates to `&IpcStr`'s SchemaRead impl; dst is initialized on Ok.
unsafe impl<'de, C: Config> SchemaRead<'de, C> for &'de Path {
    type Dst = &'de Path;

    fn read(mut reader: impl Reader<'de>, dst: &mut MaybeUninit<Self::Dst>) -> ReadResult<()> {
        let inner: &'de IpcStr = <&IpcStr as SchemaRead<'de, C>>::get(&mut reader)?;
        dst.write(Path::wrap_ref(inner));
        Ok(())
    }
}

impl Path {
    #[cfg(any(unix, target_os = "none"))]
    #[must_use]
    pub fn from_bytes(bytes: &[u8]) -> &Self {
        Self::wrap_ref(IpcStr::from_bytes(bytes))
    }

    #[cfg(windows)]
    #[must_use]
    pub fn from_wide(wide: &[u16]) -> &Self {
        Self::wrap_ref(IpcStr::from_wide(wide))
    }

    #[cfg(not(target_os = "none"))]
    pub fn strip_path_prefix<
        P: AsRef<std::path::Path>,
        R,
        F: FnOnce(Result<&std::path::Path, StripPrefixError>) -> R,
    >(
        &self,
        base: P,
        f: F,
    ) -> R {
        let me = self.inner.to_cow_os_str();
        f(vt_path::strip_path_prefix(&me, base.as_ref().as_os_str()))
    }

    /// Like [`strip_path_prefix`](Path::strip_path_prefix), but resolves
    /// `.` and `..` in the path lexically first.
    ///
    /// On Unix, a relative path is tracked as the working directory joined
    /// with it, `..` included: opening `../site` in `/repo` is tracked as
    /// `/repo/../site`, which isn't under `/repo`. On Windows, `..` is
    /// resolved before fspy sees the path.
    ///
    /// # Errors
    ///
    /// Returns an error if `base` is not a path prefix of the cleaned path.
    #[cfg(not(target_os = "none"))]
    pub fn clean_and_strip_path_prefix<P: AsRef<std::path::Path>>(
        &self,
        base: P,
    ) -> Result<PathBuf, StripPrefixError> {
        let me = self.inner.to_cow_os_str();
        vt_path::clean_and_strip_path_prefix(&me, base.as_ref().as_os_str())
    }
}

impl Debug for Path {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        <IpcStr as Debug>::fmt(&self.inner, f)
    }
}

#[cfg(unix)]
impl<'a, S: AsRef<OsStr> + ?Sized> From<&'a S> for &'a Path {
    fn from(value: &'a S) -> Self {
        Path::from_bytes(value.as_ref().as_bytes())
    }
}
