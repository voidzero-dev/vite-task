//! A shared library that ships an artifact next to itself, for the tests in
//! `fspy_artifact_tests`.

use std::slice;

use fspy_artifact::{Artifact, Slot};

/// What `artifact!` makes with the `sidecar` feature, which isn't on here because
/// it would apply to every crate that Cargo builds with this one. The tests
/// replace the source path in the built library, so any path does.
static SLOT: Slot = Slot::new("from_cdylib.txt", env!("CARGO_MANIFEST_DIR"), false);

/// Writes the path of the artifact, or the error, as UTF-8 into the `capacity`
/// bytes at `buffer`, and returns its length.
///
/// # Panics
///
/// Panics if the path isn't UTF-8, or if the buffer is too small.
///
/// # Safety
///
/// `buffer` must be valid for writes of `capacity` bytes.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn artifact_path(buffer: *mut u8, capacity: usize) -> usize {
    let result = match Artifact::sidecar(&SLOT).path("unused") {
        Ok(path) => path.into_os_string().into_string().expect("the path is UTF-8"),
        Err(err) => format!("error: {err}"),
    };
    assert!(result.len() <= capacity, "the buffer is too small");
    // SAFETY: the caller guarantees that the buffer is writable.
    let buffer = unsafe { slice::from_raw_parts_mut(buffer, capacity) };
    buffer[..result.len()].copy_from_slice(result.as_bytes());
    result.len()
}
