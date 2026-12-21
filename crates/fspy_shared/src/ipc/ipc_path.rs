use core::{fmt::Debug, mem::MaybeUninit};
#[cfg(unix)]
use std::ffi::OsStr;
#[cfg(unix)]
use std::os::unix::ffi::OsStrExt as _;
#[cfg(any(unix, windows))]
use std::{borrow::Cow, path::Path};

use bytemuck::TransparentWrapper;
use fspy_ipc_str::IpcStr;
use wincode::{
    SchemaRead, SchemaWrite,
    config::Config,
    error::{ReadResult, WriteResult},
    io::{Reader, Writer},
};

/// A path in [`super::PathAccess`], read with [`to_path`](IpcPath::to_path).
#[derive(TransparentWrapper, PartialEq, Eq, Hash)]
#[repr(transparent)]
pub struct IpcPath {
    inner: IpcStr,
}

// Manual impl: wincode derive requires Sized, but IpcPath wraps unsized IpcStr.
// SAFETY: Delegates to `IpcStr`'s SchemaWrite impl, preserving its invariants.
unsafe impl<C: Config> SchemaWrite<C> for IpcPath {
    type Src = Self;

    fn size_of(src: &Self::Src) -> WriteResult<usize> {
        <IpcStr as SchemaWrite<C>>::size_of(&src.inner)
    }

    fn write(writer: impl Writer, src: &Self::Src) -> WriteResult<()> {
        <IpcStr as SchemaWrite<C>>::write(writer, &src.inner)
    }
}

// SAFETY: Delegates to `&IpcStr`'s SchemaRead impl; dst is initialized on Ok.
unsafe impl<'de, C: Config> SchemaRead<'de, C> for &'de IpcPath {
    type Dst = &'de IpcPath;

    fn read(mut reader: impl Reader<'de>, dst: &mut MaybeUninit<Self::Dst>) -> ReadResult<()> {
        let inner: &'de IpcStr = <&IpcStr as SchemaRead<'de, C>>::get(&mut reader)?;
        dst.write(IpcPath::wrap_ref(inner));
        Ok(())
    }
}

impl IpcPath {
    #[cfg(any(unix, target_os = "none"))]
    #[must_use]
    pub fn from_bytes(bytes: &[u8]) -> &Self {
        Self::wrap_ref(IpcStr::from_bytes(bytes))
    }

    #[must_use]
    pub fn from_ipc_str(ipc_str: &IpcStr) -> &Self {
        Self::wrap_ref(ipc_str)
    }

    /// The path as a [`Path`].
    ///
    /// On Unix, this is the path as the traced process named it. A relative
    /// path is joined to the working directory without resolving `..`, so
    /// opening `../site` in `/repo` is tracked as `/repo/../site`.
    ///
    /// On Windows, this is a verbatim path (`\\?\…`) naming exactly what the
    /// traced process opened. To compare it with a path of your own, put
    /// yours in verbatim form too, as [`std::fs::canonicalize`] returns it.
    #[cfg(any(unix, windows))]
    #[must_use]
    pub fn to_path(&self) -> Cow<'_, Path> {
        match self.inner.to_cow_os_str() {
            Cow::Borrowed(path) => Cow::Borrowed(Path::new(path)),
            Cow::Owned(path) => Cow::Owned(path.into()),
        }
    }
}

impl Debug for IpcPath {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        <IpcStr as Debug>::fmt(&self.inner, f)
    }
}

#[cfg(unix)]
impl<'a, S: AsRef<OsStr> + ?Sized> From<&'a S> for &'a IpcPath {
    fn from(value: &'a S) -> Self {
        IpcPath::from_bytes(value.as_ref().as_bytes())
    }
}
