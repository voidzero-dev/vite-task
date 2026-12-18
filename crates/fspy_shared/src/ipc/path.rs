// Pure code, so its tests run on every platform.
#[cfg(any(windows, test))]
mod win32;

use core::{fmt::Debug, mem::MaybeUninit};
#[cfg(any(unix, windows))]
use std::borrow::Cow;

use fspy_ipc_str::IpcStr;
use wincode::{
    SchemaRead, SchemaWrite,
    config::Config,
    error::{ReadResult, WriteResult},
    io::{Reader, Writer},
};

/// A path accessed by a traced process, in a [`super::PathAccess`].
///
/// Convert it with [`to_path`](Path::to_path).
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
        dst.write(Path::from_ipc_str(inner));
        Ok(())
    }
}

impl Path {
    /// For the preloads: the path the traced process named, as raw bytes.
    #[doc(hidden)]
    #[cfg(any(unix, target_os = "none"))]
    #[must_use]
    pub fn from_bytes(bytes: &[u8]) -> &Self {
        Self::from_ipc_str(IpcStr::from_bytes(bytes))
    }

    /// For the preloads: the path the traced process named, as UTF-16 code
    /// units.
    #[doc(hidden)]
    #[cfg(windows)]
    #[must_use]
    pub fn from_wide(wide: &[u16]) -> &Self {
        Self::from_ipc_str(IpcStr::from_wide(wide))
    }

    const fn from_ipc_str(inner: &IpcStr) -> &Self {
        // SAFETY: `Path` is `repr(transparent)` over `IpcStr`, so both have
        // the same layout and the same pointer metadata.
        unsafe { &*(core::ptr::from_ref(inner) as *const Self) }
    }

    /// The path as a [`std::path::Path`].
    ///
    /// On Unix, this is the path as the traced process named it. A relative
    /// path is joined to the working directory without resolving `..`, so
    /// opening `../site` in `/repo` is tracked as `/repo/../site`.
    ///
    /// On Windows, an NT path (`\??\C:\…`) is converted to the Win32 path
    /// that names the same file, and a verbatim drive path (`\\?\C:\…`)
    /// is simplified to `C:\…` where that names the same file. So a drive
    /// path stays verbatim only where it needs to, such as when it is longer
    /// than `MAX_PATH`. Other paths, such as UNC ones, are kept in the form
    /// the traced process used.
    #[cfg(any(unix, windows))]
    #[must_use]
    pub fn to_path(&self) -> Cow<'_, std::path::Path> {
        #[cfg(unix)]
        return Cow::Borrowed(std::path::Path::new(self.inner.as_os_str()));
        #[cfg(windows)]
        {
            use std::os::windows::ffi::{OsStrExt as _, OsStringExt as _};

            let wide: Vec<u16> = self.inner.to_os_string().encode_wide().collect();
            Cow::Owned(std::ffi::OsString::from_wide(&win32::to_win32(&wide)).into())
        }
    }
}

impl Debug for Path {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        #[cfg(any(unix, windows))]
        return <std::path::Path as Debug>::fmt(&self.to_path(), f);
        #[cfg(not(any(unix, windows)))]
        return <IpcStr as Debug>::fmt(&self.inner, f);
    }
}
