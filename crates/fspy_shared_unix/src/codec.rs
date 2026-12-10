//! The base64 form in which values travel between processes.

use allocator_api2::{alloc::Allocator, vec::Vec};
use base64::{Engine as _, prelude::BASE64_STANDARD_NO_PAD};
use wincode::{SchemaRead, SchemaWrite, config::DefaultConfig};

/// Serializes `value` and base64-encodes it, leaking the encoded string into
/// `allocator`.
///
/// # Panics
///
/// Panics if `value` cannot be serialized.
#[must_use]
pub fn encode<'a, T, A>(value: &T, allocator: A) -> &'a [u8]
where
    T: SchemaWrite<DefaultConfig, Src = T>,
    A: Allocator + Clone + 'a,
{
    let serialized_size = usize::try_from(wincode::serialized_size(value).unwrap())
        .expect("serialized size exceeds usize");
    let mut buffer = Vec::with_capacity_in(serialized_size, allocator.clone());
    buffer.resize(serialized_size, 0);
    let mut writer: &mut [u8] = &mut buffer;
    wincode::serialize_into(&mut writer, value).unwrap();
    assert!(writer.is_empty(), "the value wrote fewer bytes than the size it reported");

    let encoded_len =
        base64::encoded_len(serialized_size, false).expect("encoded length exceeds usize");
    let mut encoded = Vec::with_capacity_in(encoded_len, allocator);
    encoded.resize(encoded_len, 0);
    let written = BASE64_STANDARD_NO_PAD.encode_slice(&buffer, &mut encoded).unwrap();
    encoded.truncate(written);
    encoded.leak()
}

/// Decodes a value from [`encode`]'s form. The value borrows decoded bytes
/// leaked into `allocator`.
///
/// # Errors
///
/// Returns an error if `encoded` is not valid base64 or does not deserialize.
pub fn decode<'a, T, A>(encoded: &[u8], allocator: A) -> Result<T, DecodeError>
where
    T: SchemaRead<'a, DefaultConfig, Dst = T>,
    A: Allocator + 'a,
{
    let mut buffer = Vec::with_capacity_in(base64::decoded_len_estimate(encoded.len()), allocator);
    buffer.resize(buffer.capacity(), 0);
    let decoded_len =
        BASE64_STANDARD_NO_PAD.decode_slice(encoded, &mut buffer).map_err(|_| DecodeError)?;
    buffer.truncate(decoded_len);
    wincode::deserialize_exact(buffer.leak()).map_err(|_| DecodeError)
}

/// The encoded form is not valid base64 or does not deserialize.
#[derive(Debug)]
pub struct DecodeError;
