//! What the two-phase cache lookup stores, in the local store and in the
//! remote cache: the digests that key each record, and the two labels a run
//! hashes into them.
//!
//! | Record      | Key fields                      |
//! | ----------- | ------------------------------- |
//! | Index entry | Lineage, weak fingerprint       |
//! | Selector    | The selector's digest           |
//! | Result      | Trust class, strong fingerprint |
//! | Manifest    | Lineage                         |
//!
//! A weak fingerprint covers what `vp run` knows before a task starts. A
//! selector, recorded by an earlier run, says what else the task depends on.
//! Observed in the current workspace, it gives the strong fingerprint, under
//! which a run in the same state stored its result.

use std::fmt;

use serde::{Deserialize, Serialize, Serializer};
use sha2::{Digest as _, Sha256};
use vt_path::RelativePathBuf;
use vt_str::Str;
use wincode::{SchemaRead, SchemaWrite, error::WriteResult};

use super::{CACHE_SCHEMA_VERSION, serialize_cache};
use crate::session::execute::selector::{Observations, Selector};

/// A 256-bit digest. Every record's key is one.
#[derive(Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord, SchemaWrite, SchemaRead)]
pub struct Digest([u8; Self::LEN]);

impl Digest {
    pub const LEN: usize = 32;

    #[must_use]
    pub const fn as_bytes(&self) -> &[u8; Self::LEN] {
        &self.0
    }

    /// The digest that `bytes` holds, if it has the length of one.
    #[must_use]
    pub fn from_slice(bytes: &[u8]) -> Option<Self> {
        bytes.try_into().ok().map(Self)
    }

    /// Lowercase hex, as archive file names spell a result's key.
    #[must_use]
    pub fn to_hex(self) -> Str {
        vt_str::format!("{self}")
    }
}

impl fmt::Display for Digest {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        for byte in self.0 {
            write!(f, "{byte:02x}")?;
        }
        Ok(())
    }
}

impl fmt::Debug for Digest {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        fmt::Display::fmt(self, f)
    }
}

impl Serialize for Digest {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        serializer.collect_str(self)
    }
}

/// Hashes a record's fields into its key. Every key starts with a domain
/// tag, the cache version, the OS and the architecture, so records of
/// different kinds, versions and platforms never share a key.
struct KeyHasher(Sha256);

impl KeyHasher {
    fn new(domain: &str) -> Self {
        Self(Sha256::new())
            .field(domain.as_bytes())
            .field(&CACHE_SCHEMA_VERSION.to_le_bytes())
            .field(std::env::consts::OS.as_bytes())
            .field(std::env::consts::ARCH.as_bytes())
    }

    /// Add a field, with its length, so two field lists never hash alike.
    fn field(mut self, bytes: &[u8]) -> Self {
        self.0.update((bytes.len() as u64).to_le_bytes());
        self.0.update(bytes);
        self
    }

    fn finish(self) -> Digest {
        let mut digest = [0; Digest::LEN];
        digest.copy_from_slice(&self.0.finalize());
        Digest(digest)
    }
}

/// The weak fingerprint of the executions whose encoded `CacheEntryKey` is
/// `key`: everything known before the task runs.
#[must_use]
pub fn weak_fingerprint(key: &[u8]) -> Digest {
    KeyHasher::new("weak").field(key).finish()
}

/// The digest that names `selector`, from its encoded form.
pub fn selector_digest(selector: &Selector) -> WriteResult<Digest> {
    Ok(KeyHasher::new("selector").field(&serialize_cache(selector)?).finish())
}

/// A digest of the files matching a task's input globs, with their hashes.
pub fn globbed_inputs_digest(
    globbed_inputs: &std::collections::BTreeMap<RelativePathBuf, u64>,
) -> WriteResult<Digest> {
    Ok(KeyHasher::new("globbed-inputs").field(&serialize_cache(globbed_inputs)?).finish())
}

/// The strong fingerprint of a task in one state: its weak fingerprint, the
/// selector that says what it depends on, and what those hold.
pub fn strong_fingerprint(
    weak: &Digest,
    selector: &Digest,
    globbed_inputs: &Digest,
    observations: &Observations,
) -> WriteResult<Digest> {
    Ok(KeyHasher::new("strong")
        .field(weak.as_bytes())
        .field(selector.as_bytes())
        .field(globbed_inputs.as_bytes())
        .field(&serialize_cache(observations)?)
        .finish())
}

/// Whose results a run accepts, and what its own results count as.
#[derive(
    Debug, Clone, Copy, PartialEq, Eq, Hash, SchemaWrite, SchemaRead, Serialize, Deserialize,
)]
#[serde(rename_all = "kebab-case")]
pub enum TrustClass {
    /// Built by a push to a protected branch, or by its merge queue.
    Protected,
    /// Built by any other run: a pull request, another branch, a scheduled
    /// or manual run, or a developer machine.
    Shared,
}

impl TrustClass {
    /// How the local store's `results` table spells the class.
    #[must_use]
    pub const fn as_column(self) -> i64 {
        match self {
            Self::Protected => 0,
            Self::Shared => 1,
        }
    }

    #[must_use]
    pub const fn from_column(column: i64) -> Option<Self> {
        match column {
            0 => Some(Self::Protected),
            1 => Some(Self::Shared),
            _ => None,
        }
    }

    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Protected => "protected",
            Self::Shared => "shared",
        }
    }
}

/// Who produced a result. `vp run -vv` can show it.
#[derive(Debug, Clone, PartialEq, Eq, SchemaWrite, SchemaRead, Serialize)]
pub struct Origin {
    pub trust: TrustClass,
    /// The branch the run belonged to, if it had one.
    pub branch: Option<Str>,
    /// The commit the run built, if the run knew it.
    pub commit: Option<Str>,
    /// The CI run, if a CI job produced the result.
    pub ci_run: Option<Str>,
}

impl Origin {
    /// The origin of a result nothing is known about, such as one a test
    /// builds.
    #[must_use]
    pub const fn unknown() -> Self {
        Self { trust: TrustClass::Shared, branch: None, commit: None, ci_run: None }
    }
}

/// The key of the result stored for `strong` by runs of the class `trust`.
/// It also names the result's output archive.
#[must_use]
pub fn result_key(trust: TrustClass, strong: &Digest) -> Digest {
    KeyHasher::new("result").field(trust.as_str().as_bytes()).field(strong.as_bytes()).finish()
}

/// The key of the list of selectors that the runs of `lineage` recorded for
/// the executions with the weak fingerprint `weak`.
#[must_use]
pub fn index_key(lineage: &str, weak: &Digest) -> Digest {
    KeyHasher::new("index").field(lineage.as_bytes()).field(weak.as_bytes()).finish()
}

/// The key the remote cache stores the selector `digest` under.
#[must_use]
pub fn selector_key(digest: &Digest) -> Digest {
    KeyHasher::new("selector-record").field(digest.as_bytes()).finish()
}

/// The key of the run manifests of `lineage`.
#[must_use]
pub fn manifest_key(lineage: &str) -> Digest {
    KeyHasher::new("manifest").field(lineage.as_bytes()).finish()
}

/// The folder of the local store that holds the output archives.
pub const ARCHIVES_DIR: &str = "archives";

/// Where the output archive of the result `key` sits in the store's folder:
/// `archives/<aa>/<key>.tar.zst`. A key names one archive, so two input
/// states of a task keep two archives.
#[must_use]
pub fn archive_name(key: &Digest) -> Str {
    let hex = key.to_hex();
    vt_str::format!("{ARCHIVES_DIR}/{}/{hex}.tar.zst", &hex[..2])
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn keys_of_different_records_differ() {
        let digest = KeyHasher::new("weak").finish();
        let keys = [
            result_key(TrustClass::Protected, &digest),
            result_key(TrustClass::Shared, &digest),
            index_key("main", &digest),
            index_key("feat", &digest),
            selector_key(&digest),
            manifest_key("main"),
            manifest_key("feat"),
        ];
        for (index, key) in keys.iter().enumerate() {
            assert!(!keys[index + 1..].contains(key), "key {index} repeats");
        }
    }

    /// Fields are length-prefixed: moving a byte between two fields changes
    /// the key.
    #[test]
    fn field_boundaries_are_hashed() {
        let joined = KeyHasher::new("index").field(b"ab").field(b"c").finish();
        let split = KeyHasher::new("index").field(b"a").field(b"bc").finish();
        assert_ne!(joined, split);
    }

    #[test]
    fn archive_name_fans_out_by_the_key_prefix() {
        let key = Digest([0xab; Digest::LEN]);
        let name = archive_name(&key);
        assert!(name.starts_with("archives/ab/abab"));
        assert!(name.ends_with(".tar.zst"));
    }

    #[test]
    fn digest_round_trips_through_a_slice() {
        let digest = manifest_key("main");
        assert_eq!(Digest::from_slice(digest.as_bytes()), Some(digest));
        assert_eq!(Digest::from_slice(&[0; 31]), None);
    }
}
