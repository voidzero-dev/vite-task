use core::mem::MaybeUninit;

use allocator_api2::{alloc::Allocator, vec::Vec};
use fspy_nostd::{BorrowedHandle, Error, Fat, Result, WideCStr};

use crate::{CString, OsCString};

// Windows paths are capped at 32,767 UTF-16 code units plus NUL.
pub const INITIAL_WIDE_LEN: usize = 260;
pub const MAX_WIDE_LEN: usize = 32_768;

/// Allocates a wide C string via a single-shot `fspy_nostd` query that reports
/// [`Error::INSUFFICIENT_BUFFER`] when the buffer is too small, doubling
/// capacity up to [`MAX_WIDE_LEN`].
///
/// # Errors
///
/// Returns [`Error::NOMEM`] if storage cannot be allocated,
/// [`Error::INVALID_DATA`] if `fill` returns a string that does not start at
/// the supplied buffer or exceeds its capacity, or the error returned by
/// `fill`.
pub fn alloc_wide_c_string_in<A: Allocator>(
    allocator: A,
    initial_capacity: usize,
    mut fill: impl for<'buf> FnMut(&'buf mut [MaybeUninit<u16>]) -> Result<WideCStr<'buf, Fat>>,
) -> Result<OsCString<Fat, A>> {
    let mut buf = Vec::new_in(allocator);
    buf.try_reserve_exact(initial_capacity.clamp(1, MAX_WIDE_LEN)).map_err(|_| Error::NOMEM)?;
    loop {
        let buf_ptr = buf.as_ptr();
        let capacity = buf.capacity();
        let result =
            fill(buf.spare_capacity_mut()).map(|path| (path.as_ptr(), path.len_with_nul()));
        match result {
            Ok((path_ptr, initialized)) => {
                // Verify `fill` actually initialized a prefix of `buf` rather
                // than returning an unrelated `'static` wide string.
                if !core::ptr::eq(path_ptr, buf_ptr) || initialized > capacity {
                    return Err(Error::INVALID_DATA);
                }
                // SAFETY: `path_ptr == buf.as_ptr()` and `initialized <= capacity`,
                // so `fill` initialized this prefix of `buf` including its
                // terminating NUL.
                unsafe { buf.set_len(initialized) };
                // SAFETY: `fill` returned a valid NUL-terminated wide C string.
                return Ok(unsafe { CString::from_vec_with_nul_unchecked(buf) });
            }
            Err(err) if err == Error::INSUFFICIENT_BUFFER && capacity < MAX_WIDE_LEN => {
                let next_capacity = capacity.saturating_mul(2).min(MAX_WIDE_LEN);
                buf.try_reserve_exact(next_capacity).map_err(|_| Error::NOMEM)?;
            }
            Err(err) => return Err(err),
        }
    }
}

/// Queries the full Win32 executable image path of `process`, allocated with
/// `allocator`.
///
/// The buffer starts at `MAX_PATH` (260 UTF-16 code units) and doubles up to
/// the Win32 extended-length path cap (32,768 UTF-16 code units including NUL)
/// while [`fspy_nostd::query_process_image_name`] reports
/// [`Error::INSUFFICIENT_BUFFER`].
///
/// # Errors
///
/// Returns [`Error::NOMEM`] if storage cannot be allocated, or the error from
/// [`fspy_nostd::query_process_image_name`].
pub fn query_process_image_name_in<A: Allocator>(
    process: BorrowedHandle<'_>,
    allocator: A,
) -> Result<OsCString<Fat, A>> {
    alloc_wide_c_string_in(allocator, INITIAL_WIDE_LEN, |buf| {
        fspy_nostd::query_process_image_name(process, buf)
    })
}

#[cfg(test)]
mod tests {
    use core::mem::MaybeUninit;

    use allocator_api2::alloc::Global;

    use super::*;

    #[test]
    fn queries_current_process_image_name_with_global_and_pooled_bump() {
        let mut scratch = vec![MaybeUninit::uninit(); MAX_WIDE_LEN];
        let expected =
            fspy_nostd::query_process_image_name(fspy_nostd::current_process(), &mut scratch)
                .unwrap();

        let global = query_process_image_name_in(fspy_nostd::current_process(), Global).unwrap();
        assert_eq!(global.as_units_with_nul(), expected.as_units_with_nul());

        let pooled =
            query_process_image_name_in(fspy_nostd::current_process(), crate::pooled_bump())
                .unwrap();
        assert_eq!(pooled.as_units_with_nul(), expected.as_units_with_nul());

        // Exercise the `ERROR_INSUFFICIENT_BUFFER` retry and doubling path.
        let grown = alloc_wide_c_string_in(crate::pooled_bump(), 4, |buf| {
            fspy_nostd::query_process_image_name(fspy_nostd::current_process(), buf)
        })
        .unwrap();
        assert_eq!(grown.as_units_with_nul(), expected.as_units_with_nul());
    }

    #[test]
    fn rejects_closure_returning_unrelated_wide_string() {
        let err = alloc_wide_c_string_in(Global, 4, |_buf| {
            Ok(fspy_nostd::wide_cstr!("unrelated").count())
        })
        .err();
        assert_eq!(err, Some(Error::INVALID_DATA));
    }
}
