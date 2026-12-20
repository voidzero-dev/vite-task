use std::{hash::Hasher as _, io};

use twox_hash::XxHash3_64;
use vt_path::AbsolutePath;

use super::redact::{node_modules_bin, pnpm_modules_manifest};

/// Hash the bytes already buffered by the reader without copying them.
pub(super) fn hash_content(mut stream: impl io::BufRead) -> io::Result<u64> {
    let mut hasher = XxHash3_64::default();
    loop {
        let buf = stream.fill_buf()?;
        let n = buf.len();
        if n == 0 {
            break;
        }
        hasher.write(buf);
        stream.consume(n);
    }
    Ok(hasher.finish())
}

pub(super) fn redacted(path: &AbsolutePath) -> bool {
    pnpm_modules_manifest::matches(path) || node_modules_bin::matches(path)
}

/// Hash the content of the file at `path`, read from `stream`. Files whose
/// content is noise hash as empty, so only whether they exist is
/// fingerprinted; see [`super::redact`].
pub(super) fn hash_file_content(path: &AbsolutePath, stream: impl io::BufRead) -> io::Result<u64> {
    if redacted(path) {
        return hash_content(io::empty());
    }
    hash_content(stream)
}

#[cfg(test)]
mod tests {
    use super::*;

    const MANIFEST: &[u8] =
        br#"{ "packageManager": "pnpm@11.24.0", "prunedAt": "Thu, 08 Oct 2026 08:18:18 GMT" }"#;
    const MANIFEST_REINSTALLED: &[u8] =
        br#"{ "packageManager": "pnpm@11.25.0", "prunedAt": "Fri, 09 Oct 2026 03:13:58 GMT" }"#;

    fn hash_at(relative_path: &str, content: &[u8]) -> u64 {
        let path = vt_path::current_dir().unwrap().join(relative_path);
        hash_file_content(&path, content).unwrap()
    }

    #[test]
    fn file_hash_is_independent_of_read_size() {
        let data = (0..=250u8).cycle().take(3 * 128 * 1024 + 17).collect::<Vec<_>>();
        let mut expected = XxHash3_64::default();
        for chunk in data.chunks(8192) {
            expected.write(chunk);
        }
        for size in [4093, 8192, 128 * 1024] {
            let reader = io::BufReader::with_capacity(size, data.as_slice());
            assert_eq!(hash_content(reader).unwrap(), expected.finish());
        }
    }

    #[test]
    fn redacted_file_hashes_without_content() {
        assert_eq!(
            hash_at("node_modules/.modules.yaml", MANIFEST),
            hash_at("node_modules/.modules.yaml", MANIFEST_REINSTALLED)
        );
    }

    #[test]
    fn other_files_hash_raw_content() {
        assert_eq!(hash_at(".modules.yaml", MANIFEST), hash_content(MANIFEST).unwrap());
    }
}
