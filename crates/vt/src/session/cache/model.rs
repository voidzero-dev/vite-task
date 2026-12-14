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
//! Each record also has the trust class of the run that stored it: whose
//! build it is. The local store keys results by it, and a remote cache's
//! server keeps the entries of each class in a partition of their own.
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
use vt_remote_cache::Partition;
use vt_str::Str;
use wincode::{SchemaRead, SchemaWrite, error::WriteResult};

use super::{CACHE_SCHEMA_VERSION, owned::WORKTREE_RECORDS_VERSION, serialize_cache};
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
/// tag, a version, the OS and the architecture, so records of different
/// kinds, versions and platforms never share a key. The version is the cache
/// version, except for a configuration's name (see [`configuration`]).
struct KeyHasher(Sha256);

impl KeyHasher {
    fn new(domain: &str) -> Self {
        Self::under(domain, CACHE_SCHEMA_VERSION)
    }

    fn under(domain: &str, version: u32) -> Self {
        Self(Sha256::new())
            .field(domain.as_bytes())
            .field(&version.to_le_bytes())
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
/// asked for, with the values they got: the envs they read by name, and
/// their queries. The local store tells the results of one strong
/// fingerprint apart by it.
pub fn envs_digest(fingerprint: &PostRunFingerprint) -> WriteResult<Digest> {
    Ok(KeyHasher::new("envs")
        .field(&serialize_cache(&fingerprint.tracked_envs)?)
        .field(&serialize_cache(&fingerprint.tracked_env_queries)?)
        .finish())
}

/// What names a configuration in the worktree records (see `super::owned`):
/// the executions whose encoded `CacheEntryKey` is `key` and whose tools got
/// the envs in `tracked_envs` and `tracked_env_queries`, the ones they read
/// by name and their queries, each with what it got. A run that failed
/// stores no fingerprint, and names its configuration from its tools'
/// reports the same way.
///
/// The local store keeps a result for each configuration under a strong
/// fingerprint, so the run that stores a result and a hit of that result
/// name the same configuration (see [`configuration_of`]).
///
/// The name is hashed under the records version, the OS and the
/// architecture, without the cache version: the records outlive a cache
/// version, and a run of the next one finds the files that its
/// configurations own. A file's id means something on one system only, so
/// the name keeps the platform.
pub fn configuration(
    key: &[u8],
    tracked_envs: &BTreeMap<Str, Option<EnvValueHash>>,
    tracked_env_queries: &BTreeMap<TrackedEnvQuery, BTreeMap<Str, EnvValueHash>>,
) -> WriteResult<Digest> {
    configuration_under(WORKTREE_RECORDS_VERSION, key, tracked_envs, tracked_env_queries)
}

/// The [`configuration`] of the run that left `fingerprint`, when `key` is
/// its encoded `CacheEntryKey`: what a hit of the run's result names.
pub fn configuration_of(key: &[u8], fingerprint: &PostRunFingerprint) -> WriteResult<Digest> {
    configuration(key, &fingerprint.tracked_envs, &fingerprint.tracked_env_queries)
}

/// [`configuration`], under the records version `version`.
fn configuration_under(
    version: u32,
    key: &[u8],
    tracked_envs: &BTreeMap<Str, Option<EnvValueHash>>,
    tracked_env_queries: &BTreeMap<TrackedEnvQuery, BTreeMap<Str, EnvValueHash>>,
) -> WriteResult<Digest> {
    Ok(KeyHasher::under("configuration", version)
        .field(key)
        .field(&serialize_cache(tracked_envs)?)
        .field(&serialize_cache(tracked_env_queries)?)
        .finish())
}

/// Whose build a result is. A run accepts the results of some classes and
/// of no other, and each class has a partition of its own in the local
/// store.
///
/// The remote cache's server assigns `protected`, `shared:<branch>` or
/// `queue:<commit>` to each entry from the credentials of the run that stored
/// it, and a result fetched from it keeps that class in the local store.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub enum TrustClass {
    /// `protected`: built by a push to a protected branch.
    Protected,
    /// `shared:<branch>`: built in CI by a run of the branch that is no push
    /// to a protected branch, such as a pull request whose head the branch
    /// is, or a scheduled run.
    Shared(Str),
    /// `queue:<commit>`: built by a merge queue run of the commit.
    Queue(Str),
    /// `local`: built by this machine outside GitHub Actions. Such a result
    /// is in no remote cache under this class: the server assigns the class
    /// of what the machine stores there.
    Local,
}

/// The name of [`TrustClass::Local`].
const LOCAL: &str = "local";

impl TrustClass {
    /// The class's name: how the local store spells it, and for a class a
    /// server assigns, the name of the server's partition.
    #[must_use]
    pub fn name(&self) -> Str {
        self.remote().map_or_else(|| Str::from(LOCAL), |partition| partition.name())
    }

    /// The class `name` names.
    #[must_use]
    pub fn from_name(name: &str) -> Option<Self> {
        if name == LOCAL {
            return Some(Self::Local);
        }
        Partition::from_name(name).map(|partition| Self::of_remote(Some(&partition)))
    }

    /// The class of a remote entry that the server keeps in `partition`. An
    /// entry without one comes from a server that keeps no partitions, and
    /// counts as `protected`.
    #[must_use]
    pub fn of_remote(partition: Option<&Partition>) -> Self {
        match partition {
            Some(Partition::Protected) | None => Self::Protected,
            Some(Partition::Shared(branch)) => Self::Shared(branch.clone()),
            Some(Partition::Queue(commit)) => Self::Queue(commit.clone()),
        }
    }

    /// The server's partition for the class. `None` for `local`, which no
    /// server assigns.
    #[must_use]
    pub fn remote(&self) -> Option<Partition> {
        match self {
            Self::Protected => Some(Partition::Protected),
            Self::Shared(branch) => Some(Partition::Shared(branch.clone())),
            Self::Queue(commit) => Some(Partition::Queue(commit.clone())),
            Self::Local => None,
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
pub fn archive_key(trust: &TrustClass, strong: &Digest, envs: &Digest) -> Digest {
    KeyHasher::new("archive")
        .field(trust.name().as_bytes())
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
pub fn archive_name(trust: &TrustClass, strong: &Digest, envs: &Digest) -> Str {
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
            archive_key(&TrustClass::Protected, &digest, &envs),
            archive_key(&TrustClass::Shared("feat".into()), &digest, &envs),
            archive_key(&TrustClass::Shared("main".into()), &digest, &envs),
            archive_key(&TrustClass::Queue("main".into()), &digest, &envs),
            archive_key(&TrustClass::Local, &digest, &envs),
            archive_key(&TrustClass::Local, &digest, &digest),
            configuration(b"key", &BTreeMap::new(), &BTreeMap::new()).unwrap(),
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
        let name = archive_name(&TrustClass::Local, &strong, &envs);
        let hex = archive_key(&TrustClass::Local, &strong, &envs).to_hex();
        assert_eq!(name, vt_str::format!("archives/{}/{hex}.tar.zst", &hex[..2]));
        assert_ne!(name, archive_name(&TrustClass::Shared("feat".into()), &strong, &envs));
        assert_ne!(name, archive_name(&TrustClass::Local, &strong, &strong));
    }

    /// A class is stored by its name, which is the name of the server's
    /// partition for the classes a server assigns.
    #[test]
    fn a_trust_class_is_read_from_its_name() {
        for (name, trust) in [
            ("local", TrustClass::Local),
            ("protected", TrustClass::Protected),
            ("shared:feat/a", TrustClass::Shared("feat/a".into())),
            ("queue:5aeb9d01", TrustClass::Queue("5aeb9d01".into())),
        ] {
            assert_eq!(trust.name(), name);
            assert_eq!(TrustClass::from_name(name), Some(trust.clone()));
            assert_eq!(trust.remote().map(|partition| partition.name()).as_deref(), {
                (name != "local").then_some(name)
            });
        }
        for name in ["", "shared", "shared:", "queue:", "release"] {
            assert_eq!(TrustClass::from_name(name), None, "{name}");
        }
        // An entry of a server that keeps no partitions counts as `protected`.
        assert_eq!(TrustClass::of_remote(None), TrustClass::Protected);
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
    }

    /// A configuration's name follows the task's config and the envs its
    /// tools got, and the records version. The cache version isn't in it:
    /// the name is the hash of those fields alone, so the records of one
    /// cache version fit the next.
    #[test]
    fn a_configuration_is_named_by_its_key_and_envs() {
        let asked = |value| BTreeMap::from([(Str::from("MODE"), Some(EnvValueHash::new(value)))]);
        let (dev, prod, none) = (asked("dev"), asked("prod"), BTreeMap::new());
        let queries = BTreeMap::new();
        let named = |key: &[u8], envs: &BTreeMap<_, _>| configuration(key, envs, &queries).unwrap();

        assert_eq!(named(b"key", &dev), named(b"key", &asked("dev")));
        assert_ne!(named(b"key", &dev), named(b"key", &prod));
        assert_ne!(named(b"key", &dev), named(b"key", &none));
        assert_ne!(named(b"key", &dev), named(b"other", &dev));

        // The run that stores a result and a hit of it name one
        // configuration, and so does a failed run, from its tools' reports.
        let fingerprint =
            PostRunFingerprint { tracked_envs: dev.clone(), ..PostRunFingerprint::default() };
        assert_eq!(configuration_of(b"key", &fingerprint).unwrap(), named(b"key", &dev));
        assert_eq!(
            configuration_of(b"key", &PostRunFingerprint::default()).unwrap(),
            named(b"key", &none)
        );

        let under = |version| configuration_under(version, b"key", &dev, &queries).unwrap();
        assert_eq!(under(WORKTREE_RECORDS_VERSION), named(b"key", &dev));
        assert_ne!(under(WORKTREE_RECORDS_VERSION + 1), named(b"key", &dev));
        let fields = Sha256::new()
            .chain_update(13u64.to_le_bytes())
            .chain_update(b"configuration")
            .chain_update(4u64.to_le_bytes())
            .chain_update(7u32.to_le_bytes())
            .chain_update((std::env::consts::OS.len() as u64).to_le_bytes())
            .chain_update(std::env::consts::OS)
            .chain_update((std::env::consts::ARCH.len() as u64).to_le_bytes())
            .chain_update(std::env::consts::ARCH)
            .chain_update(3u64.to_le_bytes())
            .chain_update(b"key")
            .chain_update((serialize_cache(&dev).unwrap().len() as u64).to_le_bytes())
            .chain_update(serialize_cache(&dev).unwrap())
            .chain_update((serialize_cache(&queries).unwrap().len() as u64).to_le_bytes())
            .chain_update(serialize_cache(&queries).unwrap())
            .finalize();
        assert_eq!(under(7).as_bytes()[..], fields[..]);
    }

    #[test]
    fn digest_round_trips_through_a_slice() {
        let digest = manifest_key("main");
        assert_eq!(Digest::from_slice(digest.as_bytes()), Some(digest));
        assert_eq!(Digest::from_slice(&[0; 31]), None);
    }
}
