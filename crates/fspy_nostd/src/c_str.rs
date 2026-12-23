use core::{
    iter::FusedIterator, marker::PhantomData, mem::MaybeUninit, num::NonZeroUsize, ptr::NonNull,
    slice,
};

use wincode::{
    ReadError, ReadResult, SchemaRead, SchemaWrite, WriteResult,
    config::Config,
    io::{Reader, Writer},
};

mod private {
    pub trait Sealed {
        const NUL: Self;
    }

    impl Sealed for u8 {
        const NUL: Self = 0;
    }

    impl Sealed for u16 {
        const NUL: Self = 0;
    }
}

/// A code unit that a [`CStr`] can be made of: `u8` or `u16`.
pub trait CStrUnit: private::Sealed + Copy + Eq {}

impl CStrUnit for u8 {}
impl CStrUnit for u16 {}

/// Marks a [`CStr`] that is only a pointer. Finding its length takes a scan for
/// the terminating NUL.
#[derive(Clone, Copy)]
#[repr(C)]
pub struct Thin {
    _private: (),
}

/// Marks a [`CStr`] that stores its length next to the pointer.
#[derive(Clone, Copy)]
pub struct Fat {
    len_with_nul: NonZeroUsize,
}

/// A borrowed NUL-terminated string.
///
/// `R` says whether the length is stored: [`Thin`] strings are only a pointer,
/// and [`Fat`] strings are a pointer and a length. `U` is the type of the code
/// units, `u8` by default.
///
/// A thin string has the same memory layout as a non-null `*const U`, so it can
/// be read directly from a C structure or array.
///
/// ```
/// use fspy_nostd::{CStr, Fat, Thin};
///
/// let thin = CStr::<Thin>::from(c"abc");
/// let fat = thin.count();
/// assert_eq!(fat.as_units(), b"abc");
/// assert_eq!(fat.len_with_nul(), 4);
///
/// assert!(CStr::<Fat>::from_units_with_nul(b"abc\0").is_some());
/// assert!(CStr::<Fat>::from_units_with_nul(b"abc").is_none());
/// ```
///
/// With `u8` units, a thin string also implements wincode's [`SchemaWrite`] and
/// [`SchemaRead`]. The string it reads borrows from the input.
#[derive(Clone, Copy)]
#[repr(C)]
pub struct CStr<'a, R, U: CStrUnit = u8> {
    ptr: NonNull<U>,
    repr: R,
    lifetime: PhantomData<&'a U>,
}

// SAFETY: a C string is a shared borrow of its code units, like `&[U]`, and
// `u8` and `u16` can be read from any thread.
unsafe impl<R: Send, U: CStrUnit> Send for CStr<'_, R, U> {}

// SAFETY: as above.
unsafe impl<R: Sync, U: CStrUnit> Sync for CStr<'_, R, U> {}

const _: () = {
    use core::mem::{align_of, offset_of, size_of};
    assert!(size_of::<Thin>() == 0);
    assert!(align_of::<Thin>() == 1);
    assert!(size_of::<CStr<'_, Thin>>() == size_of::<*const u8>());
    assert!(align_of::<CStr<'_, Thin>>() == align_of::<*const u8>());
    assert!(offset_of!(CStr<'_, Thin>, ptr) == 0);
    assert!(size_of::<CStr<'_, Thin, u16>>() == size_of::<*const u16>());
    assert!(align_of::<CStr<'_, Thin, u16>>() == align_of::<*const u16>());
    assert!(offset_of!(CStr<'_, Thin, u16>, ptr) == 0);
};

/// A borrowed NUL-terminated string of `u16` code units, as Windows functions
/// ending in `W` take.
pub type WideCStr<'a, R> = CStr<'a, R, u16>;

/// A borrowed NUL-terminated string in the form the operating system takes
/// paths: `u8` units on Linux and macOS, `u16` units on Windows.
#[cfg(any(target_os = "linux", target_os = "none", target_os = "macos"))]
pub type OsCStr<'a, R> = CStr<'a, R>;
/// A borrowed NUL-terminated string in the form the operating system takes
/// paths: `u8` units on Linux and macOS, `u16` units on Windows.
#[cfg(windows)]
pub type OsCStr<'a, R> = WideCStr<'a, R>;

/// An iterator over the code units of a string, without the terminating NUL.
/// Returned by [`CStr::units`].
#[derive(Clone)]
pub struct Units<'a, U: CStrUnit> {
    ptr: NonNull<U>,
    lifetime: PhantomData<&'a U>,
}

impl<U: CStrUnit> Iterator for Units<'_, U> {
    type Item = U;

    #[inline]
    fn next(&mut self) -> Option<Self::Item> {
        // SAFETY: `ptr` starts within a valid C string and is advanced only
        // after reading a non-NUL code unit, so it remains readable and never
        // moves beyond the terminating NUL.
        unsafe {
            let unit = self.ptr.read();
            if unit == U::NUL {
                None
            } else {
                self.ptr = self.ptr.add(1);
                Some(unit)
            }
        }
    }
}

impl<U: CStrUnit> FusedIterator for Units<'_, U> {}

impl<R, U: CStrUnit> CStr<'_, R, U> {
    /// Returns a pointer to the first code unit.
    #[must_use]
    pub const fn as_ptr(&self) -> *const U {
        self.ptr.as_ptr()
    }

    /// Returns the [`Thin`] or [`Fat`] value of this string.
    #[must_use]
    pub fn into_repr(self) -> R {
        self.repr
    }
}

impl Fat {
    /// Returns the number of code units, including the terminating NUL.
    #[must_use]
    pub const fn len_with_nul(self) -> usize {
        self.len_with_nul.get()
    }
}

impl<'a, U: CStrUnit> CStr<'a, Thin, U> {
    /// Makes a string from a pointer. This doesn't read the string.
    ///
    /// # Safety
    ///
    /// `ptr` must point to a NUL-terminated string that stays valid and
    /// unchanged for `'a`.
    #[must_use]
    pub const unsafe fn from_non_null(ptr: NonNull<U>) -> Self {
        Self { ptr, repr: Thin { _private: () }, lifetime: PhantomData }
    }

    /// Makes a string from a pointer. This doesn't read the string.
    ///
    /// # Safety
    ///
    /// `ptr` must not be null, and must point to a NUL-terminated string that
    /// stays valid and unchanged for `'a`.
    #[must_use]
    pub const unsafe fn from_ptr(ptr: *const U) -> Self {
        // SAFETY: the caller guarantees that `ptr` is non-null.
        let ptr = unsafe { NonNull::new_unchecked(ptr.cast_mut()) };
        // SAFETY: the caller guarantees the remaining C string invariants.
        unsafe { Self::from_non_null(ptr) }
    }

    /// Makes a string from a pointer, or returns `None` if it is null. This
    /// doesn't read the string.
    ///
    /// Use this for a pointer that comes from other code, which may pass null
    /// where a call takes a string.
    ///
    /// # Safety
    ///
    /// Unless `ptr` is null, it must point to a NUL-terminated string that
    /// stays valid and unchanged for `'a`.
    #[must_use]
    pub const unsafe fn try_from_ptr(ptr: *const U) -> Option<Self> {
        match NonNull::new(ptr.cast_mut()) {
            // SAFETY: the caller upholds the C string invariants.
            Some(ptr) => Some(unsafe { Self::from_non_null(ptr) }),
            None => None,
        }
    }

    /// Iterates over the code units, without the terminating NUL.
    #[inline]
    #[must_use]
    pub const fn units(self) -> Units<'a, U> {
        Units { ptr: self.ptr, lifetime: PhantomData }
    }

    /// Scans for the terminating NUL and returns the same string with its
    /// length.
    #[inline]
    #[must_use]
    pub fn count(self) -> CStr<'a, Fat, U> {
        let count = self.units().count();

        CStr {
            ptr: self.ptr,
            repr: Fat {
                // SAFETY: adding the terminator makes the represented length
                // nonzero, and a valid allocation cannot contain `usize::MAX`
                // non-NUL code units.
                len_with_nul: unsafe { NonZeroUsize::new_unchecked(count + 1) },
            },
            lifetime: PhantomData,
        }
    }
}

impl<'a, U: CStrUnit> CStr<'a, Fat, U> {
    /// Makes a string from code units that include the terminating NUL.
    ///
    /// Returns [`None`] if `units` doesn't end with a NUL or has another NUL
    /// before the end.
    #[must_use]
    pub fn from_units_with_nul(units: &'a [U]) -> Option<Self> {
        let (last, rest) = units.split_last()?;
        if *last != U::NUL || rest.contains(&U::NUL) {
            return None;
        }
        // SAFETY: `units` ends with exactly one NUL code unit and contains no
        // other NUL code units.
        Some(unsafe { Self::from_units_with_nul_unchecked(units) })
    }

    /// Like [`from_units_with_nul`](Self::from_units_with_nul), without the
    /// checks.
    ///
    /// # Safety
    ///
    /// `units` must end with a NUL and have no other NUL.
    #[must_use]
    pub const unsafe fn from_units_with_nul_unchecked(units: &'a [U]) -> Self {
        Self {
            // SAFETY: a valid C string is nonempty, so its pointer is non-null.
            ptr: unsafe { NonNull::new_unchecked(units.as_ptr().cast_mut()) },
            repr: Fat {
                // SAFETY: a valid C string contains at least its terminating NUL.
                len_with_nul: unsafe { NonZeroUsize::new_unchecked(units.len()) },
            },
            lifetime: PhantomData,
        }
    }

    /// Returns the same string without its length.
    #[must_use]
    pub const fn as_thin(self) -> CStr<'a, Thin, U> {
        CStr { ptr: self.ptr, repr: Thin { _private: () }, lifetime: PhantomData }
    }

    /// Returns the code units without the terminating NUL.
    #[must_use]
    pub const fn as_units(&self) -> &'a [U] {
        let units = self.as_units_with_nul();
        units.split_at(units.len() - 1).0
    }

    /// Returns the code units, including the terminating NUL.
    #[must_use]
    pub const fn as_units_with_nul(&self) -> &'a [U] {
        // SAFETY: this view carries the exact initialized C string length.
        unsafe { slice::from_raw_parts(self.ptr.as_ptr(), self.len_with_nul()) }
    }

    /// Returns the number of code units, including the terminating NUL.
    #[must_use]
    pub const fn len_with_nul(&self) -> usize {
        self.repr.len_with_nul()
    }
}

impl<'a> From<&'a core::ffi::CStr> for CStr<'a, Thin> {
    #[inline]
    fn from(value: &'a core::ffi::CStr) -> Self {
        // SAFETY: `core::ffi::CStr` is guaranteed non-null, immutable, and
        // NUL-terminated for `'a`.
        unsafe { Self::from_ptr(value.as_ptr().cast()) }
    }
}

impl<'a> From<&'a core::ffi::CStr> for CStr<'a, Fat> {
    #[inline]
    fn from(value: &'a core::ffi::CStr) -> Self {
        // SAFETY: `core::ffi::CStr::to_bytes_with_nul` ends with a single NUL
        // byte and contains no interior NULs.
        unsafe { Self::from_units_with_nul_unchecked(value.to_bytes_with_nul()) }
    }
}

// SAFETY: `size_of` and `write` describe the same byte slice, the string
// with its NUL, so `size_of` returns exactly what `write` writes.
unsafe impl<C: Config> SchemaWrite<C> for CStr<'_, Thin> {
    type Src = Self;

    fn size_of(src: &Self) -> WriteResult<usize> {
        <[u8] as SchemaWrite<C>>::size_of(src.count().as_units_with_nul())
    }

    fn write(writer: impl Writer, src: &Self) -> WriteResult<()> {
        <[u8] as SchemaWrite<C>>::write(writer, src.count().as_units_with_nul())
    }
}

/// Borrows the string from the serialized bytes. Fails unless they have exactly
/// one NUL, at the end.
// SAFETY: `read` initializes `dst` only when it returns `Ok`.
unsafe impl<'de, C: Config> SchemaRead<'de, C> for CStr<'de, Thin> {
    type Dst = Self;

    fn read(reader: impl Reader<'de>, dst: &mut MaybeUninit<Self>) -> ReadResult<()> {
        let units = <&'de [u8] as SchemaRead<'de, C>>::get(reader)?;
        let c_str = CStr::<Fat>::from_units_with_nul(units)
            .ok_or(ReadError::InvalidValue("C string without a single trailing NUL"))?;
        dst.write(c_str.as_thin());
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use core::{mem::size_of, ptr::NonNull};

    use wincode::{ReadError, config::DefaultConfig};

    use super::{CStr, Fat, Thin, WideCStr};

    #[test]
    fn representations_retain_the_expected_metadata() {
        // SAFETY: the input contains one trailing NUL.
        let fat = unsafe { CStr::<Fat>::from_units_with_nul_unchecked(b"abc\0") };
        // SAFETY: the input contains one trailing NUL.
        let counted = unsafe { CStr::<Thin>::from_ptr(c"abc".as_ptr().cast()) }.count();

        assert_eq!(size_of::<CStr<'_, Thin>>(), size_of::<*const u8>());
        assert_eq!(size_of::<CStr<'_, Fat>>(), size_of::<(*const u8, usize)>());
        assert_eq!(size_of::<WideCStr<'_, Thin>>(), size_of::<*const u16>());
        assert_eq!(size_of::<WideCStr<'_, Fat>>(), size_of::<(*const u16, usize)>());
        assert_eq!(fat.len_with_nul(), 4);
        assert_eq!(fat.as_units(), b"abc");
        assert_eq!(fat.as_units_with_nul(), b"abc\0");
        assert_eq!(counted.as_units_with_nul(), fat.as_units_with_nul());
    }

    #[test]
    fn checked_construction_accepts_only_a_single_trailing_nul() {
        let checked = CStr::<Fat>::from_units_with_nul(b"abc\0").unwrap();

        assert_eq!(checked.as_units(), b"abc");
        assert_eq!(checked.len_with_nul(), 4);
        assert!(CStr::<Fat>::from_units_with_nul(b"").is_none());
        assert!(CStr::<Fat>::from_units_with_nul(b"abc").is_none());
        assert!(CStr::<Fat>::from_units_with_nul(b"a\0c\0").is_none());
        assert!(WideCStr::<Fat>::from_units_with_nul(&[0u16]).is_some());
    }

    #[test]
    fn thin_view_accepts_a_checked_non_null_pointer() {
        let ptr = NonNull::new(c"abc".as_ptr().cast_mut().cast()).unwrap();
        // SAFETY: the literal is an immutable NUL-terminated string.
        let thin = unsafe { CStr::<Thin>::from_non_null(ptr) };

        assert!(thin.units().eq(b"abc".iter().copied()));
    }

    #[test]
    fn thin_units_exclude_the_nul_and_remain_fused() {
        let mut units = {
            // SAFETY: the literal is NUL-terminated and outlives the iterator.
            let thin = unsafe { CStr::<Thin>::from_ptr(c"abc".as_ptr().cast()) };
            thin.units()
        };

        assert_eq!(units.by_ref().collect::<Vec<_>>(), b"abc");
        assert_eq!(units.next(), None);
        assert_eq!(units.next(), None);
    }

    #[test]
    fn wide_strings_iterate_and_retain_code_unit_lengths() {
        let units = [u16::from(b'a'), u16::from(b'b'), 0];
        // SAFETY: the input contains one trailing NUL.
        let fat = unsafe { WideCStr::<Fat>::from_units_with_nul_unchecked(&units) };
        // SAFETY: the same input is immutable and NUL-terminated.
        let thin = unsafe { WideCStr::<Thin>::from_ptr(units.as_ptr()) };

        assert!(thin.units().eq([u16::from(b'a'), u16::from(b'b')]));
        assert_eq!(thin.count().as_units_with_nul(), units);
        assert_eq!(fat.as_units(), [u16::from(b'a'), u16::from(b'b')]);
        assert_eq!(fat.len_with_nul(), 3);
    }

    #[test]
    fn thin_strings_round_trip_through_wincode_without_copying() {
        for string in [c"", c"abc", c"/a:b/c", c"\xff\xfe"] {
            let thin = CStr::<Thin>::from(string);
            let bytes = wincode::serialize(&thin).unwrap();
            assert_eq!(
                bytes.len(),
                <CStr<'_, Thin> as wincode::SchemaWrite<DefaultConfig>>::size_of(&thin).unwrap()
            );

            let decoded: CStr<'_, Thin> = wincode::deserialize(&bytes).unwrap();
            assert_eq!(decoded.count().as_units_with_nul(), string.to_bytes_with_nul());
            // The decoded string borrows the serialized bytes.
            assert!(bytes.as_ptr_range().contains(&decoded.as_ptr()));
        }
    }

    #[test]
    fn wincode_rejects_strings_without_a_single_trailing_nul() {
        for units in [&b""[..], b"abc", b"a\0c\0", b"\0\0"] {
            let bytes = wincode::serialize(units).unwrap();
            assert!(matches!(
                wincode::deserialize::<CStr<'_, Thin>>(&bytes),
                Err(ReadError::InvalidValue(_))
            ));
        }
    }
}
