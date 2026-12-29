//! Encoding cache entries: serializing and compressing them, within a size
//! limit.

use std::io::{self, Read as _};

use wincode::{SchemaReadOwned, SchemaWrite, error::WriteError};

use super::{TaskCacheConfig, deserialize_cache, serialize_cache};

/// Why a value can't be encoded.
#[derive(Debug, thiserror::Error)]
pub enum EncodeValueError {
    #[error("failed to encode the cache entry")]
    Encode(#[from] WriteError),
    #[error("failed to compress the cache entry")]
    Compress(#[source] io::Error),
    /// The value is too large to be read back.
    #[error("cache entry is larger than {} MiB", MAX_VALUE_SIZE >> 20)]
    TooLarge,
}

/// Why a stored value can't be decoded.
#[derive(Debug, thiserror::Error)]
pub enum DecodeValueError {
    #[error(transparent)]
    Decompress(io::Error),
    #[error("value decompresses to more than {} MiB", MAX_VALUE_SIZE >> 20)]
    TooLarge,
    #[error(transparent)]
    Decode(wincode::error::ReadError),
}

/// The zstd level values are compressed at: the default, as for output
/// archives. A value is compressed when its task finishes, and this level
/// shrinks even the largest about 7x in milliseconds. Higher levels shrink
/// values only about a fifth more, at several times the cost.
const VALUE_COMPRESSION_LEVEL: i32 = zstd::DEFAULT_COMPRESSION_LEVEL;

/// The most bytes a value may take before compression. Values are at most a
/// few MB, so this only stops a corrupt or hostile one, such as a zstd bomb
/// from a remote cache, from exhausting memory. Larger values aren't stored,
/// since they couldn't be read back.
const MAX_VALUE_SIZE: u64 = 32 << 20;

/// Serialize a value and compress it.
pub(super) fn encode_value<T>(value: &T) -> Result<Vec<u8>, EncodeValueError>
where
    T: SchemaWrite<TaskCacheConfig, Src = T>,
{
    let serialized = serialize_cache(value)?;
    if u64::try_from(serialized.len()).map_or(true, |len| len > MAX_VALUE_SIZE) {
        return Err(EncodeValueError::TooLarge);
    }
    zstd::bulk::compress(&serialized, VALUE_COMPRESSION_LEVEL).map_err(EncodeValueError::Compress)
}

/// Decode a value that [`encode_value`] encoded. It's decompressed through a
/// reader that stops after [`MAX_VALUE_SIZE`] bytes, whatever size its frame
/// declares.
pub(super) fn decode_value<T>(bytes: &[u8]) -> Result<T, DecodeValueError>
where
    T: SchemaReadOwned<TaskCacheConfig, Dst = T>,
{
    let decoder = zstd::Decoder::with_buffer(bytes).map_err(DecodeValueError::Decompress)?;
    let mut reader = decoder.take(MAX_VALUE_SIZE + 1);
    let mut decompressed = Vec::new();
    reader.read_to_end(&mut decompressed).map_err(DecodeValueError::Decompress)?;
    if reader.limit() == 0 {
        return Err(DecodeValueError::TooLarge);
    }
    deserialize_cache(&decompressed).map_err(DecodeValueError::Decode)
}

#[cfg(test)]
pub(super) mod tests {
    use std::{collections::BTreeMap, sync::Arc, time::Duration};

    use vt_str::Str;

    use super::*;
    use crate::session::{
        cache::CacheEntryValue,
        execute::{
            fingerprint::PostRunFingerprint,
            pipe::{OutputKind, StdOutput},
        },
    };

    pub fn cache_value() -> CacheEntryValue {
        CacheEntryValue {
            post_run_fingerprint: PostRunFingerprint::default(),
            std_outputs: Arc::new([StdOutput {
                kind: OutputKind::StdOut,
                content: b"built\n".to_vec(),
            }]),
            duration: Duration::from_millis(5),
            globbed_inputs: BTreeMap::new(),
            output_archive: Some(Str::from("uploader.tar.zst")),
        }
    }

    #[test]
    fn encoded_value_round_trips() {
        let value = cache_value();
        let encoded = encode_value(&value).unwrap();
        let serialized = serialize_cache(&value).unwrap();
        assert_eq!(zstd::decode_all(encoded.as_slice()).unwrap(), serialized);
        assert_eq!(
            serialize_cache(&decode_value::<CacheEntryValue>(&encoded).unwrap()).unwrap(),
            serialized
        );
    }

    #[test]
    fn value_that_is_not_zstd_is_corrupt() {
        let uncompressed = serialize_cache(&cache_value()).unwrap();
        let encoded = encode_value(&cache_value()).unwrap();
        let truncated = encoded[..encoded.len() - 1].to_vec();
        let trailing = [encoded.as_slice(), b"\0"].concat();
        for value in [b"not a cache value".to_vec(), uncompressed, truncated, trailing] {
            let error = decode_value::<CacheEntryValue>(&value).unwrap_err();
            assert!(matches!(error, DecodeValueError::Decompress(_)), "{error:?}");
        }
    }

    #[test]
    fn value_past_the_limit_is_not_encoded_or_decoded() {
        let content = vec![b'a'; usize::try_from(MAX_VALUE_SIZE).unwrap()];
        let value = CacheEntryValue {
            std_outputs: Arc::new([StdOutput { kind: OutputKind::StdOut, content }]),
            output_archive: None,
            ..cache_value()
        };
        assert!(matches!(encode_value(&value), Err(EncodeValueError::TooLarge)));
        // As a broken server could send it. It would decode if it weren't too
        // large.
        let compressed =
            zstd::bulk::compress(&serialize_cache(&value).unwrap(), VALUE_COMPRESSION_LEVEL)
                .unwrap();
        let error = decode_value::<CacheEntryValue>(&compressed).unwrap_err();
        assert!(matches!(error, DecodeValueError::TooLarge), "{error:?}");
    }

    #[test]
    fn compressed_bytes_that_are_not_a_cache_value_are_corrupt() {
        let mut trailing = serialize_cache(&cache_value()).unwrap();
        trailing.push(0);
        for bytes in [b"not a cache value".as_slice(), &trailing] {
            let value = zstd::bulk::compress(bytes, VALUE_COMPRESSION_LEVEL).unwrap();
            let error = decode_value::<CacheEntryValue>(&value).unwrap_err();
            assert!(matches!(error, DecodeValueError::Decode(_)), "{error:?}");
        }
    }
}
