//! [`IpcStr`], an OS string that processes on the same machine can send each
//! other with [`wincode`].
//!
//! Build a `Box<IpcStr>` from anything that is `AsRef<OsStr>`, serialize it,
//! and deserialize it on the other side as `&IpcStr` to borrow from the
//! received bytes, or as `Box<IpcStr>` to own the string.
//! [`IpcStr::to_cow_os_str`] converts it back.

#![cfg_attr(not(feature = "std"), no_std)]

#[cfg(any(windows, feature = "fspy_os"))]
extern crate alloc;

#[cfg(windows)]
use alloc::boxed::Box;
#[cfg(any(windows, feature = "fspy_os"))]
use alloc::vec::Vec;
#[cfg(windows)]
use core::alloc::AllocError;
#[cfg(any(unix, windows, feature = "fspy_os"))]
use core::alloc::Allocator;
use core::{fmt::Debug, mem::MaybeUninit};
#[cfg(all(windows, feature = "std"))]
use std::ffi::OsString;
#[cfg(all(unix, feature = "std"))]
use std::os::unix::ffi::OsStrExt as _;
#[cfg(all(windows, feature = "std"))]
use std::os::windows::ffi::{OsStrExt as _, OsStringExt as _};
#[cfg(feature = "std")]
use std::{borrow::Cow, ffi::OsStr};

#[cfg(any(unix, target_os = "none"))]
use bstr::BStr;
#[cfg(feature = "fspy_os")]
use fspy_os::{Fat, OsCString};
use ref_cast::{RefCastCustom, ref_cast_custom};
use wincode::{
    SchemaRead, SchemaWrite,
    config::Config,
    error::{ReadResult, WriteResult},
    io::{Reader, Writer},
};

/// An OS string that can be serialized with [`wincode`] and read back
/// unchanged, valid Unicode or not.
///
/// It is unsized, like [`str`]: use it as `&IpcStr` or `Box<IpcStr>`. Both
/// implement [`SchemaWrite`] and [`SchemaRead`], and reading a `&IpcStr`
/// borrows from the input.
///
/// # Encoding
///
/// On Unix, the bytes of the [`OsStr`].
///
/// On Windows, UTF-8 if the string is valid UTF-16. A string with an unpaired
/// surrogate has no UTF-8 form, so it is the byte `0xFF` followed by the
/// string's UTF-16LE code units. Valid UTF-8 never starts with `0xFF`.
///
/// Each string has one encoding, so comparing or hashing two `IpcStr`s
/// compares or hashes the strings.
///
/// The encoding is only meant to be read on the platform that wrote it.
/// Reading it on another one is memory-safe, but returns an error or a
/// different string.
///
/// # Errors when deserializing
///
/// On Windows, reading fails if the bytes are not the encoding of a string.
/// On Unix, any bytes are accepted.
#[derive(RefCastCustom, PartialEq, Eq, Hash)]
#[repr(transparent)]
pub struct IpcStr {
    // On Windows, always a valid encoding (see the type docs): every
    // constructor and `SchemaRead` ensure it, and `to_cow_os_str` relies on
    // it.
    data: [u8],
}

/// The first byte of an [`IpcStr`] holding UTF-16 on Windows. It never
/// starts valid UTF-8.
#[cfg(windows)]
const WIDE_MARKER: u8 = 0xFF;

impl IpcStr {
    /// Wraps bytes that are a valid encoding (see the type docs).
    #[ref_cast_custom]
    const fn wrap_ref(data: &[u8]) -> &Self;

    /// Wraps owned bytes that are a valid encoding (see the type docs).
    #[cfg(any(windows, feature = "std"))]
    fn wrap_box<A: Allocator>(data: Box<[u8], A>) -> Box<Self, A> {
        let (ptr, allocator) = Box::into_raw_with_allocator(data);
        // SAFETY: `IpcStr` is `repr(transparent)` over `[u8]`, so both have
        // the same layout and pointer metadata; the allocation keeps its
        // layout and allocator.
        unsafe { Box::from_raw_in(ptr as *mut Self, allocator) }
    }

    /// Borrows the bytes of an OS string, without a terminating NUL.
    ///
    /// Available on Unix and on targets without an OS. To borrow from an
    /// [`OsStr`], a path or a `str`, use `From` instead.
    ///
    /// ```
    /// # #[cfg(unix)] {
    /// use fspy_ipc_str::IpcStr;
    ///
    /// let from_bytes = IpcStr::from_bytes(b"/tmp/foo");
    /// let from_str: &IpcStr = "/tmp/foo".into();
    /// assert_eq!(from_bytes, from_str);
    /// # }
    /// ```
    #[cfg(any(unix, target_os = "none"))]
    #[must_use]
    pub const fn from_bytes(bytes: &[u8]) -> &Self {
        Self::wrap_ref(bytes)
    }

    /// Encodes a UTF-16 string, such as a path from a Windows API, into a box
    /// allocated in `allocator`. `wide` doesn't include a terminating NUL and
    /// may contain unpaired surrogates.
    ///
    /// Available on Windows.
    ///
    /// ```
    /// # #[cfg(windows)] {
    /// use fspy_ipc_str::IpcStr;
    ///
    /// let wide = [0x48, 0x69]; // "Hi"
    /// let string = IpcStr::from_wide_in(&wide, std::alloc::Global)?;
    /// assert_eq!(string, Box::<IpcStr>::from("Hi"));
    /// # }
    /// # Ok::<(), Box<dyn std::error::Error>>(())
    /// ```
    ///
    /// # Errors
    ///
    /// Returns [`AllocError`] if `allocator` can't allocate the string.
    #[cfg(windows)]
    pub fn from_wide_in<A: Allocator>(
        wide: &[u16],
        allocator: A,
    ) -> Result<Box<Self, A>, AllocError> {
        let mut buf = Vec::new_in(allocator);
        // Paths are almost always ASCII. Checking the whole string without an
        // early exit and then narrowing it lets both loops be vectorized.
        if wide.iter().fold(0, |all, &unit| all | unit) < 0x80 {
            buf.try_reserve_exact(wide.len()).map_err(|_| AllocError)?;
            #[expect(clippy::cast_possible_truncation, reason = "every unit is ASCII")]
            buf.extend(wide.iter().map(|&unit| unit as u8));
            return Ok(Self::wrap_box(buf.into_boxed_slice()));
        }

        let utf8_len = char::decode_utf16(wide.iter().copied())
            .try_fold(0usize, |len, char| char.map(|char| len + char.len_utf8()));

        if let Ok(utf8_len) = utf8_len {
            buf.try_reserve_exact(utf8_len).map_err(|_| AllocError)?;
            for char in char::decode_utf16(wide.iter().copied()) {
                let Ok(char) = char else {
                    unreachable!("wide was validated as UTF-16 above");
                };
                buf.extend_from_slice(char.encode_utf8(&mut [0; 4]).as_bytes());
            }
        } else {
            let len =
                wide.len().checked_mul(2).and_then(|len| len.checked_add(1)).ok_or(AllocError)?;
            buf.try_reserve_exact(len).map_err(|_| AllocError)?;
            buf.push(WIDE_MARKER);
            for unit in wide {
                buf.extend_from_slice(&unit.to_le_bytes());
            }
        }
        Ok(Self::wrap_box(buf.into_boxed_slice()))
    }

    /// Whether `data` is a valid encoding on Windows (see the type docs).
    #[cfg(windows)]
    fn is_valid_encoding(data: &[u8]) -> bool {
        match data {
            [WIDE_MARKER, wide @ ..] => {
                wide.len().is_multiple_of(2)
                    && char::decode_utf16(
                        wide.as_chunks::<2>().0.iter().map(|&unit| u16::from_le_bytes(unit)),
                    )
                    .any(|char| char.is_err())
            }
            _ => core::str::from_utf8(data).is_ok(),
        }
    }

    /// Checks that `data` read from IPC is a valid encoding.
    #[cfg(windows)]
    fn validate(data: &[u8]) -> ReadResult<&[u8]> {
        if !Self::is_valid_encoding(data) {
            return Err(wincode::error::invalid_value(
                "IPC string is neither UTF-8 nor UTF-16 with an unpaired surrogate",
            ));
        }
        Ok(data)
    }

    /// The UTF-8 string, or `None` for the UTF-16 form.
    #[cfg(windows)]
    fn as_str(&self) -> Option<&str> {
        if self.data.first() == Some(&WIDE_MARKER) {
            return None;
        }
        // SAFETY: data that doesn't start with the marker is valid UTF-8 (see
        // the field docs).
        Some(unsafe { core::str::from_utf8_unchecked(&self.data) })
    }

    /// The UTF-16 code units, decoded from the bytes after the marker.
    #[cfg(windows)]
    fn wide_units(&self) -> impl Iterator<Item = u16> + '_ {
        self.data
            .get(1..)
            .unwrap_or_default()
            .as_chunks::<2>()
            .0
            .iter()
            .map(|&unit| u16::from_le_bytes(unit))
    }

    /// Borrows the string as an [`OsStr`].
    ///
    /// Available on Unix. [`to_cow_os_str`](Self::to_cow_os_str) works on
    /// Windows too.
    #[cfg(all(unix, feature = "std"))]
    #[must_use]
    pub fn as_os_str(&self) -> &OsStr {
        OsStr::from_bytes(&self.data)
    }

    /// Copies the string into an [`OsString`].
    ///
    /// Available on Windows. [`to_cow_os_str`](Self::to_cow_os_str) works on
    /// Unix too, and avoids the copy for most strings.
    #[cfg(all(windows, feature = "std"))]
    #[must_use]
    pub fn to_os_string(&self) -> OsString {
        self.to_cow_os_str().into_owned()
    }

    /// Converts the string to an [`OsStr`].
    ///
    /// The result is borrowed, except on Windows for a string with an unpaired
    /// surrogate, which has to be decoded.
    #[cfg(feature = "std")]
    #[must_use]
    pub fn to_cow_os_str(&self) -> Cow<'_, OsStr> {
        #[cfg(windows)]
        return self.as_str().map_or_else(
            || Cow::Owned(OsString::from_wide(&self.wide_units().collect::<Vec<_>>())),
            |str| Cow::Borrowed(OsStr::new(str)),
        );
        #[cfg(unix)]
        return Cow::Borrowed(self.as_os_str());
    }
}

#[cfg(feature = "fspy_os")]
impl IpcStr {
    /// Copies the string into a NUL-terminated string allocated in
    /// `allocator`, to pass to system calls. It is made of bytes on Unix and
    /// UTF-16 code units on Windows.
    ///
    /// Returns [`None`] if the string contains a NUL or the allocation fails.
    #[must_use]
    pub fn to_os_c_string_in<A: Allocator>(&self, allocator: A) -> Option<OsCString<Fat, A>> {
        #[cfg(any(unix, target_os = "none"))]
        {
            let mut units = Vec::new_in(allocator);
            units.try_reserve_exact(self.data.len() + 1).ok()?;
            units.extend_from_slice(&self.data);
            units.push(0);
            OsCString::from_vec_with_nul(units)
        }
        #[cfg(windows)]
        {
            // UTF-8 takes at least a byte per UTF-16 unit, and the UTF-16
            // form 2 bytes per unit.
            let mut units = Vec::new_in(allocator);
            units.try_reserve_exact(self.data.len() + 1).ok()?;
            match self.as_str() {
                Some(str) => units.extend(str.encode_utf16()),
                None => units.extend(self.wide_units()),
            }
            units.push(0);
            OsCString::from_vec_with_nul(units)
        }
    }
}

impl Debug for IpcStr {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        #[cfg(any(unix, target_os = "none"))]
        return <BStr as Debug>::fmt(BStr::new(&self.data), f);
        // As `OsStr` does, which needs `std`.
        #[cfg(windows)]
        {
            use core::fmt::Write as _;

            if let Some(str) = self.as_str() {
                return <str as Debug>::fmt(str, f);
            }
            f.write_char('"')?;
            for char in char::decode_utf16(self.wide_units()) {
                match char {
                    Ok(char) => write!(f, "{}", char.escape_debug())?,
                    Err(error) => write!(f, "\\u{{{:x}}}", error.unpaired_surrogate())?,
                }
            }
            f.write_char('"')
        }
    }
}

// Manual impl: wincode derive requires Sized, but IpcStr wraps unsized [u8].
// SAFETY: Delegates to `[u8]`'s SchemaWrite impl, preserving its size/write invariants.
unsafe impl<C: Config> SchemaWrite<C> for IpcStr {
    type Src = Self;

    fn size_of(src: &Self::Src) -> WriteResult<usize> {
        <[u8] as SchemaWrite<C>>::size_of(&src.data)
    }

    fn write(writer: impl Writer, src: &Self::Src) -> WriteResult<()> {
        <[u8] as SchemaWrite<C>>::write(writer, &src.data)
    }
}

// SchemaRead for &IpcStr: zero-copy borrow from input bytes, checked once
// SAFETY: Delegates to `&[u8]`'s SchemaRead impl; dst is initialized on Ok.
unsafe impl<'de, C: Config> SchemaRead<'de, C> for &'de IpcStr {
    type Dst = &'de IpcStr;

    fn read(mut reader: impl Reader<'de>, dst: &mut MaybeUninit<Self::Dst>) -> ReadResult<()> {
        let data: &'de [u8] = <&[u8] as SchemaRead<'de, C>>::get(&mut reader)?;
        #[cfg(windows)]
        let data = IpcStr::validate(data)?;
        dst.write(IpcStr::wrap_ref(data));
        Ok(())
    }
}

// SAFETY: Delegates to `IpcStr`'s SchemaWrite impl, preserving its invariants.
#[cfg(feature = "std")]
unsafe impl<C: Config> SchemaWrite<C> for Box<IpcStr> {
    type Src = Self;

    fn size_of(src: &Self::Src) -> WriteResult<usize> {
        <IpcStr as SchemaWrite<C>>::size_of(src)
    }

    fn write(writer: impl Writer, src: &Self::Src) -> WriteResult<()> {
        <IpcStr as SchemaWrite<C>>::write(writer, src)
    }
}

// SchemaRead for Box<IpcStr>: owned decode
// SAFETY: Delegates to `&[u8]`'s SchemaRead impl; dst is initialized on Ok.
#[cfg(feature = "std")]
unsafe impl<'de, C: Config> SchemaRead<'de, C> for Box<IpcStr> {
    type Dst = Self;

    fn read(mut reader: impl Reader<'de>, dst: &mut MaybeUninit<Self::Dst>) -> ReadResult<()> {
        let data: &[u8] = <&[u8] as SchemaRead<'de, C>>::get(&mut reader)?;
        #[cfg(windows)]
        let data = IpcStr::validate(data)?;
        dst.write(IpcStr::wrap_box(data.into()));
        Ok(())
    }
}

#[cfg(all(unix, feature = "std"))]
impl<'a, S: AsRef<OsStr> + ?Sized> From<&'a S> for &'a IpcStr {
    fn from(value: &'a S) -> Self {
        IpcStr::from_bytes(value.as_ref().as_bytes())
    }
}

#[cfg(feature = "std")]
impl<S: AsRef<OsStr>> From<S> for Box<IpcStr> {
    #[cfg(unix)]
    fn from(value: S) -> Self {
        IpcStr::wrap_box(value.as_ref().as_bytes().into())
    }

    #[cfg(windows)]
    fn from(value: S) -> Self {
        let value = value.as_ref();
        if let Some(str) = value.to_str() {
            return IpcStr::wrap_box(str.as_bytes().into());
        }
        // Not UTF-8, so it has an unpaired surrogate: the UTF-16 form.
        let mut data = vec![WIDE_MARKER];
        for unit in value.encode_wide() {
            data.extend_from_slice(&unit.to_le_bytes());
        }
        IpcStr::wrap_box(data.into_boxed_slice())
    }
}

#[cfg(all(test, windows))]
mod tests {
    use std::{
        alloc::{Global, Layout},
        ptr::NonNull,
    };

    use super::*;

    struct FailingAllocator;

    // SAFETY: `allocate` always fails, so `deallocate` is unreachable.
    unsafe impl Allocator for FailingAllocator {
        fn allocate(&self, _layout: Layout) -> Result<NonNull<[u8]>, AllocError> {
            Err(AllocError)
        }

        unsafe fn deallocate(&self, _ptr: NonNull<u8>, _layout: Layout) {}
    }

    fn wide(str: &str) -> Vec<u16> {
        str.encode_utf16().collect()
    }

    fn encode(wide: &[u16]) -> Box<IpcStr> {
        IpcStr::from_wide_in(wide, Global).unwrap()
    }

    /// Serializes `ipc_str`, reads it back both ways, and returns its UTF-16
    /// code units.
    fn round_trip(ipc_str: &IpcStr) -> Vec<u16> {
        let encoded = wincode::serialize(ipc_str).unwrap();
        let borrowed: &IpcStr = wincode::deserialize(&encoded).unwrap();
        let owned: Box<IpcStr> = wincode::deserialize(&encoded).unwrap();
        assert_eq!(&*owned, borrowed);
        borrowed.to_cow_os_str().encode_wide().collect()
    }

    #[test]
    fn valid_utf16_is_utf8() {
        for str in ["", r"C:\foo\bar", "ünï\u{4E2D}\u{10348}code"] {
            let ipc_str = encode(&wide(str));
            assert_eq!(&ipc_str.data, str.as_bytes());
            assert!(matches!(ipc_str.to_cow_os_str(), Cow::Borrowed(_)));
            assert_eq!(round_trip(&ipc_str), wide(str));
            assert_eq!(*Box::<IpcStr>::from(str), *ipc_str);
        }
    }

    #[test]
    fn allocation_failure_returns_err() {
        let empty = IpcStr::from_wide_in(&[], FailingAllocator).unwrap();
        assert_eq!(empty.data, []);
        assert!(IpcStr::from_wide_in(&wide("abc"), FailingAllocator).is_err());
        assert!(IpcStr::from_wide_in(&wide("ünï"), FailingAllocator).is_err());
        assert!(IpcStr::from_wide_in(&[0xD800], FailingAllocator).is_err());
    }

    #[test]
    fn unpaired_surrogates_are_utf16() {
        let units = [u16::from(b'a'), 0xD800, u16::from(b'b')];
        let ipc_str = encode(&units);
        assert_eq!(&ipc_str.data, &[WIDE_MARKER, b'a', 0, 0x00, 0xD8, b'b', 0]);
        assert_eq!(round_trip(&ipc_str), units);
        assert_eq!(*Box::<IpcStr>::from(OsString::from_wide(&units)), *ipc_str);
    }

    #[test]
    #[expect(clippy::disallowed_macros, reason = "this crate doesn't depend on vt_str")]
    fn debug_matches_os_str() {
        for units in [
            wide(r"C:\foo\bar"),
            wide("\u{4E2D}\n\"\u{10348}"),
            [&wide(r"C:\")[..], &[0xD800], &wide("\n\"\u{10348}")].concat(),
        ] {
            let os_string = OsString::from_wide(&units);
            assert_eq!(format!("{:?}", encode(&units)), format!("{os_string:?}"));
        }
    }

    #[cfg(feature = "fspy_os")]
    #[test]
    fn decodes_to_c_strings() {
        for units in [wide(r"C:\foo"), vec![0xDC00, u16::from(b'x')]] {
            let ipc_str = encode(&units);
            let c_string = ipc_str.to_os_c_string_in(Global).unwrap();
            assert_eq!(c_string.as_units(), units);
        }
    }

    #[test]
    fn invalid_encodings_are_rejected() {
        for data in [
            &b"\xC0\x80"[..],
            &[WIDE_MARKER, b'a'],
            // An unpaired surrogate and an odd trailing byte.
            &[WIDE_MARKER, 0x00, 0xD8, b'a'],
            // Valid UTF-16, the empty string and a surrogate pair included,
            // must be UTF-8 instead.
            &[WIDE_MARKER],
            &[WIDE_MARKER, b'a', 0],
            &[WIDE_MARKER, 0x00, 0xD8, 0x00, 0xDC],
        ] {
            let encoded = wincode::serialize(data).unwrap();
            assert!(wincode::deserialize::<&IpcStr>(&encoded).is_err(), "{data:?}");
            assert!(wincode::deserialize::<Box<IpcStr>>(&encoded).is_err(), "{data:?}");
        }
    }
}
