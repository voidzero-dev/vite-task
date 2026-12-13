//! What the two-phase cache lookup stores, in the local store and in the
//! remote cache: the digests that key each record, and the two labels a run
//! hashes into them.
//!
//! | Record      | Key fields                |
//! | ----------- | ------------------------- |
//! | Index entry | Lineage, weak fingerprint |
//! | Selector    | The selector's digest     |
//! | Result      | Strong fingerprint        |
//! | Manifest    | Lineage                   |
//!
//! Each record also has the trust class of the run that stored it. The local
//! store keys results by it, and a remote cache's server keeps the entries
//! of each class in a partition of their own.
//!
//! A weak fingerprint covers a task's config. With the files that match its
//! input globs it gives the pre-run fingerprint: what `vp run` knows before
//! the task starts. A selector, recorded by an earlier run, names the other
//! paths the task depends on. Observed in the current workspace, it gives
//! the strong fingerprint, under which a run in the same state stored its
//! result.
//!
//! The envs a task's tools asked for are in no key. A result records them,
//! and a lookup compares them with the current ones once it has the result,
//! so a strong fingerprint holds one result per state of those envs.

use std::{collections::BTreeMap, fmt};

use serde::{Serialize, Serializer};
use sha2::{Digest as _, Sha256};
use vt_path::RelativePathBuf;
use vt_plan::cache_metadata::EnvValueHash;
use vt_remote_cache::Class;
use vt_str::Str;
use wincode::{SchemaRead, SchemaWrite, error::WriteResult};

use super::{CACHE_SCHEMA_VERSION, serialize_cache};
use crate::session::execute::{
    fingerprint::{PostRunFingerprint, TrackedEnvQuery},
    selector::{Observations, Selector},
};

/// A 256-bit digest. Every record's key is one.
#[derive(Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord, SchemaWrite, SchemaRead)]
pub struct Digest([u8; Self::LEN]);

impl Digest {
    pub const LEN: usize = 32;

    #[must_use]
    pub const fn as_bytes(&self) -> &[u8; Self::LEN] {
        &self.0
    }

    /// The digest that `bytes` are.
    #[cfg(test)]
    #[must_use]
    pub const fn from_array(bytes: [u8; Self::LEN]) -> Self {
        Self(bytes)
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
/// `key`: the task's config, without the content of any file.
#[must_use]
pub fn weak_fingerprint(key: &[u8]) -> Digest {
    KeyHasher::new("weak").field(key).finish()
}

/// The pre-run fingerprint of an execution: its weak fingerprint, and the
/// files matching its input globs with their hashes. Everything `vp run`
/// knows before the task starts.
pub fn pre_run_fingerprint(
    weak: &Digest,
    globbed_inputs: &BTreeMap<RelativePathBuf, u64>,
) -> WriteResult<Digest> {
    Ok(KeyHasher::new("pre-run")
        .field(weak.as_bytes())
        .field(&serialize_cache(globbed_inputs)?)
        .finish())
}

/// The digest that names `selector`, from its encoded form.
pub fn selector_digest(selector: &Selector) -> WriteResult<Digest> {
    Ok(KeyHasher::new("selector").field(&serialize_cache(selector)?).finish())
}

/// The strong fingerprint of a task in one state: its pre-run fingerprint,
/// the selector that names the other paths it depends on, and what those
/// hold.
pub fn strong_fingerprint(
    pre_run: &Digest,
    selector: &Digest,
    observations: &Observations,
) -> WriteResult<Digest> {
    Ok(KeyHasher::new("strong")
        .field(pre_run.as_bytes())
        .field(selector.as_bytes())
        .field(&serialize_cache(observations)?)
        .finish())
}

/// The strong fingerprint that the run which left `fingerprint` stored its
/// result under, when `selector` is the digest of its selector: what a
/// lookup computes when the workspace holds what the run observed.
pub fn recorded_strong_fingerprint(
    pre_run: &Digest,
    selector: &Digest,
    fingerprint: &PostRunFingerprint,
) -> WriteResult<Digest> {
    strong_fingerprint(pre_run, selector, &Observations::recorded(fingerprint))
}

/// A digest of the envs that the tools of the run which left `fingerprint`
/// asked for, with the values they got. The local store tells the results of
/// one strong fingerprint apart by it.
pub fn envs_digest(fingerprint: &PostRunFingerprint) -> WriteResult<Digest> {
    tracked_envs_digest(&fingerprint.tracked_envs, &fingerprint.tracked_env_queries)
}

/// [`envs_digest`], from what a run's tools asked for: the envs they read by
/// name, and their queries, each with what it got. A run that failed stores
/// no fingerprint, and names its configuration with this digest too.
pub fn tracked_envs_digest(
    tracked_envs: &BTreeMap<Str, Option<EnvValueHash>>,
    tracked_env_queries: &BTreeMap<TrackedEnvQuery, BTreeMap<Str, EnvValueHash>>,
) -> WriteResult<Digest> {
    Ok(KeyHasher::new("envs")
        .field(&serialize_cache(tracked_envs)?)
        .field(&serialize_cache(tracked_env_queries)?)
        .finish())
}

/// What names a configuration in the local store: the executions with the
/// weak fingerprint `weak` whose tools got the envs that `envs` digests. The
/// local store keeps a result for each of them under a strong fingerprint, so
/// the run that stores a result and a hit of that result name the same
/// configuration. The store keeps the files that a configuration's runs and
/// hits put into a worktree under it (see `super::owned`).
#[must_use]
pub fn configuration(weak: &Digest, envs: &Digest) -> Digest {
    KeyHasher::new("configuration").field(weak.as_bytes()).field(envs.as_bytes()).finish()
}

/// Whose results a run accepts, and what its own results count as in the
/// local store.
///
/// The remote cache's server assigns `protected` or `shared` to each entry
/// from the credentials of the run that stored it, and a result fetched from
/// it keeps that class in the local store.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum TrustClass {
    /// Built by a push to a protected branch, or by its merge queue.
    Protected,
    /// Built by any other run in CI: a pull request, another branch, a
    /// scheduled or manual run.
    Shared,
    /// Built by this machine outside GitHub Actions. Such a result is in no
    /// remote cache under this class: the server assigns the class of what
    /// the machine stores there.
    Local,
}

impl TrustClass {
    /// How the local store's `results` table spells the class.
    #[must_use]
    pub const fn as_column(self) -> i64 {
        match self {
            Self::Protected => 0,
            Self::Shared => 1,
            Self::Local => 2,
        }
    }

    #[must_use]
    pub const fn from_column(column: i64) -> Option<Self> {
        match column {
            0 => Some(Self::Protected),
            1 => Some(Self::Shared),
            2 => Some(Self::Local),
            _ => None,
        }
    }

    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Protected => "protected",
            Self::Shared => "shared",
            Self::Local => "local",
        }
    }

    /// The class of a remote entry that the server put in the partition
    /// `class`. An entry without one comes from a server that keeps no
    /// partitions, and counts as `protected`.
    #[must_use]
    pub const fn of_remote(class: Option<Class>) -> Self {
        match class {
            Some(Class::Protected) | None => Self::Protected,
            Some(Class::Shared) => Self::Shared,
        }
    }
}

/// Who produced a result, as the run that stored it states: nothing here is
/// checked. The trust class of a remote result comes from the server.
#[derive(Debug, Clone, PartialEq, Eq, SchemaWrite, SchemaRead, Serialize)]
pub struct Origin {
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
        Self { branch: None, commit: None, ci_run: None }
    }
}

/// The key the remote cache stores the results for `strong` under. The
/// server keeps the entries of each trust class apart.
#[must_use]
pub fn result_key(strong: &Digest) -> Digest {
    KeyHasher::new("result").field(strong.as_bytes()).finish()
}

/// What names the output archive of the result that the local store keeps for
/// `strong` in the class `trust`, from a run whose tools got the envs that
/// `envs` digests.
#[must_use]
pub fn archive_key(trust: TrustClass, strong: &Digest, envs: &Digest) -> Digest {
    KeyHasher::new("archive")
        .field(trust.as_str().as_bytes())
        .field(strong.as_bytes())
        .field(envs.as_bytes())
        .finish()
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

/// Where the output archive of the result that the store keeps for `strong`
/// and `envs` in the class `trust` sits in the store's folder:
/// `archives/<aa>/<key>.tar.zst`, with their [`archive_key`]. Two input
/// states of a task keep two archives, as do two states of the envs its
/// tools asked for.
#[must_use]
pub fn archive_name(trust: TrustClass, strong: &Digest, envs: &Digest) -> Str {
    let hex = archive_key(trust, strong, envs).to_hex();
    vt_str::format!("{ARCHIVES_DIR}/{}/{hex}.tar.zst", &hex[..2])
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn keys_of_different_records_differ() {
        let digest = KeyHasher::new("weak").finish();
        let envs = envs_digest(&PostRunFingerprint::default()).unwrap();
        let keys = [
            result_key(&digest),
            archive_key(TrustClass::Protected, &digest, &envs),
            archive_key(TrustClass::Shared, &digest, &envs),
            archive_key(TrustClass::Local, &digest, &envs),
            archive_key(TrustClass::Local, &digest, &digest),
            configuration(&digest, &envs),
            configuration(&envs, &digest),
            pre_run_fingerprint(&digest, &BTreeMap::new()).unwrap(),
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
        let (strong, envs) = (Digest([0xab; Digest::LEN]), Digest([0xcd; Digest::LEN]));
        let name = archive_name(TrustClass::Local, &strong, &envs);
        let hex = archive_key(TrustClass::Local, &strong, &envs).to_hex();
        assert_eq!(name, vt_str::format!("archives/{}/{hex}.tar.zst", &hex[..2]));
        assert_ne!(name, archive_name(TrustClass::Shared, &strong, &envs));
        assert_ne!(name, archive_name(TrustClass::Local, &strong, &strong));
    }

    /// The files an input glob matches are part of the pre-run fingerprint,
    /// and so of every result's key.
    #[test]
    fn the_pre_run_fingerprint_covers_the_matched_files() {
        let weak = weak_fingerprint(b"key");
        let files = |hash| BTreeMap::from([(RelativePathBuf::new("src/a.ts").unwrap(), hash)]);
        let pre_run = |files| pre_run_fingerprint(&weak, &files).unwrap();
        assert_eq!(pre_run(files(1)), pre_run(files(1)));
        assert_ne!(pre_run(files(1)), pre_run(files(2)));
        assert_ne!(pre_run(files(1)), pre_run(BTreeMap::new()));
        assert_ne!(pre_run(BTreeMap::new()), weak);
    }

    /// The envs a task's tools asked for are in no key: two runs that got
    /// different values store under one strong fingerprint, and the envs'
    /// digest tells their results apart.
    #[test]
    fn tool_asked_envs_stay_out_of_the_strong_fingerprint() {
        let pre_run = pre_run_fingerprint(&weak_fingerprint(b"key"), &BTreeMap::new()).unwrap();
        let ran_with = |value| PostRunFingerprint {
            tracked_envs: BTreeMap::from([(Str::from("MODE"), Some(EnvValueHash::new(value)))]),
            ..PostRunFingerprint::default()
        };
        let (dev, prod) = (ran_with("dev"), ran_with("prod"));
        let selector = selector_digest(&Selector::of(&dev)).unwrap();
        assert_eq!(selector, selector_digest(&Selector::default()).unwrap());
        assert_eq!(
            recorded_strong_fingerprint(&pre_run, &selector, &dev).unwrap(),
            recorded_strong_fingerprint(&pre_run, &selector, &prod).unwrap()
        );
        assert_ne!(envs_digest(&dev).unwrap(), envs_digest(&prod).unwrap());
        assert_eq!(envs_digest(&dev).unwrap(), envs_digest(&ran_with("dev")).unwrap());
        // A run that stored no result names its envs the same way.
        assert_eq!(
            tracked_envs_digest(&dev.tracked_envs, &dev.tracked_env_queries).unwrap(),
            envs_digest(&dev).unwrap()
        );
    }

    #[test]
    fn digest_round_trips_through_a_slice() {
        let digest = manifest_key("main");
        assert_eq!(Digest::from_slice(digest.as_bytes()), Some(digest));
        assert_eq!(Digest::from_slice(&[0; 31]), None);
    }
}
