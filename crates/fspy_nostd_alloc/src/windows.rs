use allocator_api2::{alloc::Allocator, vec::Vec};
use fspy_nostd::{BorrowedHandle, Error, Fat, Result};

use crate::{CString, OsCString};

// Windows paths are capped at 32,767 UTF-16 code units plus NUL.
const INITIAL_WIDE_LEN: usize = 260;
const MAX_WIDE_LEN: usize = 32_768;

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
    query_process_image_name_with_initial_capacity(process, allocator, INITIAL_WIDE_LEN)
}

fn query_process_image_name_with_initial_capacity<A: Allocator>(
    process: BorrowedHandle<'_>,
    allocator: A,
    initial_capacity: usize,
) -> Result<OsCString<Fat, A>> {
    let mut buf = Vec::new_in(allocator);
    buf.try_reserve_exact(initial_capacity.clamp(1, MAX_WIDE_LEN)).map_err(|_| Error::NOMEM)?;
    loop {
        let result = fspy_nostd::query_process_image_name(process, buf.spare_capacity_mut())
            .map(|path| path.len_with_nul());
        match result {
            Ok(initialized) => {
                // SAFETY: `query_process_image_name` initialized this prefix
                // including its terminating NUL.
                unsafe { buf.set_len(initialized) };
                // SAFETY: `query_process_image_name` returned one NUL-terminated
                // wide C string.
                return Ok(unsafe { CString::from_vec_with_nul_unchecked(buf) });
            }
            Err(err) if err == Error::INSUFFICIENT_BUFFER && buf.capacity() < MAX_WIDE_LEN => {
                let next_capacity = buf.capacity().saturating_mul(2).min(MAX_WIDE_LEN);
                buf.try_reserve_exact(next_capacity).map_err(|_| Error::NOMEM)?;
            }
            Err(err) => return Err(err),
        }
    }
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
        let grown = query_process_image_name_with_initial_capacity(
            fspy_nostd::current_process(),
            crate::pooled_bump(),
            4,
        )
        .unwrap();
        assert_eq!(grown.as_units_with_nul(), expected.as_units_with_nul());
    }
}
