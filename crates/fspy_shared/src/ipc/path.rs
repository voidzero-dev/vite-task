use core::{fmt::Debug, mem::MaybeUninit};
#[cfg(any(unix, windows))]
use std::borrow::Cow;

use fspy_ipc_str::IpcStr;
use ref_cast::{RefCastCustom, ref_cast_custom};
use wincode::{
    SchemaRead, SchemaWrite,
    config::Config,
    error::{ReadResult, WriteResult},
    io::{Reader, Writer},
};

/// A path a traced process accessed, recorded in a [`super::PathAccess`].
///
/// Read it with [`to_path`](Self::to_path), which says what form fspy
/// records it in. Equality and hashing compare the path in that form, and
/// fspy records the same path in the same form every time (verbatim on
/// Windows), so they can be used to dedupe accesses.
#[derive(RefCastCustom, PartialEq, Eq, Hash)]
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
    #[ref_cast_custom]
    const fn wrap_ref(inner: &IpcStr) -> &Self;

    // The constructors are for the fspy crates' own use.

    #[doc(hidden)]
    #[cfg(any(unix, target_os = "none"))]
    #[must_use]
    pub const fn from_bytes(bytes: &[u8]) -> &Self {
        Self::wrap_ref(IpcStr::from_bytes(bytes))
    }

    #[doc(hidden)]
    #[must_use]
    pub const fn from_ipc_str(ipc_str: &IpcStr) -> &Self {
        Self::wrap_ref(ipc_str)
    }

    /// The path as a [`std::path::Path`].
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
    pub fn to_path(&self) -> Cow<'_, std::path::Path> {
        match self.inner.to_cow_os_str() {
            Cow::Borrowed(path) => Cow::Borrowed(std::path::Path::new(path)),
            Cow::Owned(path) => Cow::Owned(path.into()),
        }
    }
}

impl Debug for Path {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        <IpcStr as Debug>::fmt(&self.inner, f)
    }
}
