use std::{
    cell::RefCell,
    collections::{BTreeMap, hash_map::Entry},
    ffi::OsStr,
    fmt,
    rc::Rc,
    sync::Arc,
};

use rustc_hash::FxHashMap;
use serde::{Serialize, Serializer};
use sha2::{Digest as _, Sha256};
use vt_casefold::EnvName;
use vt_glob::env::{EnvGlobError, EnvGlobSet};
use vt_graph::config::EnvConfig;
use vt_str::Str;
use wincode::{SchemaRead, SchemaWrite};

const SHA256_DIGEST_LEN: usize = 32;
const SHA256_PREFIX: &str = "sha256:";

/// Name of the environment variable set to `1` in every process a task spawns.
///
/// Lets a tool tell that it is running as part of a task rather than having
/// been invoked directly.
pub const MARKER_ENV_NAME: &str = "VP_RUN";

/// SHA-256 digest of a fingerprinted environment variable value.
#[derive(SchemaWrite, SchemaRead, PartialEq, Eq, Clone, Copy)]
pub struct EnvValueHash([u8; SHA256_DIGEST_LEN]);

impl EnvValueHash {
    #[must_use]
    pub fn new(value: &str) -> Self {
        let digest = Sha256::digest(value.as_bytes());
        let mut bytes = [0; SHA256_DIGEST_LEN];
        bytes.copy_from_slice(&digest);
        Self(bytes)
    }
}

impl fmt::LowerHex for EnvValueHash {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        for byte in self.0 {
            write!(f, "{byte:02x}")?;
        }
        Ok(())
    }
}

impl fmt::Display for EnvValueHash {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{SHA256_PREFIX}{self:x}")
    }
}

impl fmt::Debug for EnvValueHash {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        fmt::Display::fmt(self, f)
    }
}

// Serialization is only for plan snapshot testing; cache storage uses wincode.
impl Serialize for EnvValueHash {
    fn serialize<S>(&self, serializer: S) -> Result<S::Ok, S::Error>
    where
        S: Serializer,
    {
        serializer.collect_str(&format_args!("{SHA256_PREFIX}{self:x}"))
    }
}

/// Compiles env patterns, each distinct set of them once.
///
/// Most commands in a plan have the same env patterns, and compiling them takes longer than
/// matching a command's envs. The key holds every pattern in full, and whether a set matches a
/// name depends on nothing else: not on the order of the patterns, nor on the envs, which
/// differ between commands.
///
/// Pass one by reference to every resolve that should share the cache.
#[derive(Debug, Default)]
pub struct EnvGlobSets {
    compiled: RefCell<FxHashMap<Vec<Str>, Rc<EnvGlobSet>>>,
}

impl EnvGlobSets {
    fn get<'a>(
        &self,
        patterns: impl Iterator<Item = &'a Str> + Clone,
    ) -> Result<Rc<EnvGlobSet>, EnvGlobError> {
        // The lists come from hash sets, so equal ones can be in different orders.
        let mut key: Vec<Str> = patterns.clone().cloned().collect();
        key.sort_unstable();
        let mut compiled = self.compiled.borrow_mut();
        Ok(match compiled.entry(key) {
            Entry::Occupied(entry) => Rc::clone(entry.get()),
            // Compiled in the order given, which decides the pattern an error names.
            Entry::Vacant(entry) => Rc::clone(entry.insert(Rc::new(EnvGlobSet::new(patterns)?))),
        })
    }
}

/// Environment variable fingerprints for a task execution.
///
/// Contents of this struct are only for fingerprinting and cache key computation.
/// The actual environment variables to be passed to the execution are in
/// `SpawnCommand::spawn_envs`.
#[derive(Debug, SchemaWrite, SchemaRead, Serialize, PartialEq, Eq, Clone)]
pub struct EnvFingerprints {
    /// Environment variables that should be fingerprinted for this execution.
    ///
    /// Use `BTreeMap` to ensure stable order.
    pub fingerprinted_envs: BTreeMap<Str, EnvValueHash>,

    /// Environment variable names that should be passed through without values being fingerprinted.
    ///
    /// Names are still included in the fingerprint so that changes to these names can invalidate the cache.
    pub untracked_env_config: Arc<[Str]>,
}

#[derive(Debug, thiserror::Error)]
pub enum ResolveEnvError {
    #[error("Failed to resolve envs with invalid glob patterns")]
    GlobError {
        #[source]
        #[from]
        glob_error: EnvGlobError,
    },

    #[error("Env value is not valid unicode: {key} = {value:?}")]
    EnvValueIsNotValidUnicode { key: Str, value: Arc<OsStr> },
}
impl EnvFingerprints {
    /// Resolves from all available envs and env config.
    ///
    /// Before the call, `envs` is expected to contain all available envs.
    /// After the call, it will be modified to contain only envs to be passed to the execution (fingerprinted + untracked).
    ///
    /// After pattern filtering, `FORCE_COLOR=1` is inserted as a fallback if
    /// nothing else set it, so cached output is always colored by default.
    /// Tasks that need a different value (e.g. `FORCE_COLOR=0` to suppress
    /// ANSI for a misbehaving tool) can opt in to passthrough by listing
    /// `FORCE_COLOR` in `env` or `untrackedEnv`.
    ///
    /// `glob_sets` keeps the compiled patterns for later calls and doesn't change the result.
    pub fn resolve(
        envs: &mut FxHashMap<EnvName<Arc<OsStr>>, Arc<OsStr>>,
        env_config: &EnvConfig,
        glob_sets: &EnvGlobSets,
    ) -> Result<Self, ResolveEnvError> {
        // Collect all envs matching fingerprinted or untracked envs in env_config
        let patterns =
            glob_sets.get(env_config.untracked_env.iter().chain(&env_config.fingerprinted_envs))?;
        *envs = resolve_envs_with_patterns(envs.iter(), &patterns);

        // Ensure cached output is colored by default. Skipped if the user
        // opted into passing `FORCE_COLOR` through (via `env` / `untrackedEnv`)
        // and the parent supplied a value — in that case the user's choice
        // wins, even `FORCE_COLOR=0`.
        envs.entry(EnvName::new(Arc::<OsStr>::from(OsStr::new("FORCE_COLOR"))))
            .or_insert_with(|| Arc::<OsStr>::from(OsStr::new("1")));

        // Resolve fingerprinted envs
        let mut fingerprinted_envs = BTreeMap::<Str, EnvValueHash>::new();
        if !env_config.fingerprinted_envs.is_empty() {
            let fingerprinted_env_patterns = glob_sets.get(env_config.fingerprinted_envs.iter())?;
            for (name, value) in envs.iter() {
                let Some(name) = name.inner().to_str() else {
                    continue;
                };
                if !fingerprinted_env_patterns.is_match(name) {
                    continue;
                }
                let Some(value) = value.to_str() else {
                    return Err(ResolveEnvError::EnvValueIsNotValidUnicode {
                        key: name.into(),
                        value: Arc::clone(value),
                    });
                };
                fingerprinted_envs.insert(name.into(), EnvValueHash::new(value));
            }
        }

        Ok(Self {
            fingerprinted_envs,
            // Save untracked_env names sorted for deterministic cache fingerprinting
            untracked_env_config: {
                let mut sorted: Vec<Str> = env_config.untracked_env.iter().cloned().collect();
                sorted.sort();
                sorted.into()
            },
        })
    }
}

fn resolve_envs_with_patterns<'a>(
    env_vars: impl Iterator<Item = (&'a EnvName<Arc<OsStr>>, &'a Arc<OsStr>)>,
    patterns: &EnvGlobSet,
) -> FxHashMap<EnvName<Arc<OsStr>>, Arc<OsStr>> {
    env_vars
        .filter_map(|(name, value)| {
            let name_str = name.inner().to_str()?;
            if patterns.is_match(name_str) { Some((name.clone(), Arc::clone(value))) } else { None }
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use vt_graph::config::DEFAULT_UNTRACKED_ENV;

    use super::*;

    fn create_test_envs(pairs: Vec<(&str, &str)>) -> FxHashMap<EnvName<Arc<OsStr>>, Arc<OsStr>> {
        pairs
            .into_iter()
            .map(|(k, v)| (EnvName::new(Arc::from(OsStr::new(k))), Arc::from(OsStr::new(v))))
            .collect()
    }

    fn create_env_config(fingerprinted: &[&str], untracked: &[&str]) -> EnvConfig {
        EnvConfig {
            fingerprinted_envs: fingerprinted.iter().map(|s| Str::from(*s)).collect(),
            untracked_env: untracked.iter().map(|s| Str::from(*s)).collect(),
        }
    }

    /// Resolves with nothing compiled before.
    fn resolve(
        envs: &mut FxHashMap<EnvName<Arc<OsStr>>, Arc<OsStr>>,
        env_config: &EnvConfig,
    ) -> Result<EnvFingerprints, ResolveEnvError> {
        EnvFingerprints::resolve(envs, env_config, &EnvGlobSets::default())
    }

    fn hash(value: &str) -> EnvValueHash {
        EnvValueHash::new(value)
    }

    #[test]
    fn test_force_color_defaults_to_one_when_user_does_not_opt_in() {
        // The user did not list `FORCE_COLOR` in `env` or `untrackedEnv`, so
        // the parent's value is filtered out by the pattern step. The
        // post-resolution fallback then inserts `FORCE_COLOR=1` so cached
        // output is colored.
        let mut envs = create_test_envs(vec![("PATH", "/usr/bin"), ("FORCE_COLOR", "2")]);
        let env_config = create_env_config(&[], &["PATH"]);

        let _result = resolve(&mut envs, &env_config).unwrap();

        let force_color_value = envs
            .get(EnvName::from_ref(OsStr::new("FORCE_COLOR")))
            .expect("FORCE_COLOR should be present after resolution");
        assert_eq!(force_color_value.to_str().unwrap(), "1");
    }

    #[test]
    fn test_force_color_defaults_to_one_when_absent_from_parent() {
        // Parent env has no `FORCE_COLOR` at all. The fallback still inserts
        // `FORCE_COLOR=1` so the child emits colored output.
        let mut envs = create_test_envs(vec![("PATH", "/usr/bin")]);
        let env_config = create_env_config(&[], &["PATH"]);

        let _result = resolve(&mut envs, &env_config).unwrap();

        assert_eq!(
            envs.get(EnvName::from_ref(OsStr::new("FORCE_COLOR"))).unwrap().to_str().unwrap(),
            "1"
        );
    }

    #[test]
    fn test_force_color_passthrough_when_user_opts_in_via_untracked() {
        // If the user lists `FORCE_COLOR` in `untrackedEnv`, the parent's
        // value passes through verbatim and the fallback is skipped.
        let mut envs = create_test_envs(vec![("FORCE_COLOR", "0")]);
        let env_config = create_env_config(&[], &["FORCE_COLOR"]);

        let result = resolve(&mut envs, &env_config).unwrap();

        assert_eq!(
            envs.get(EnvName::from_ref(OsStr::new("FORCE_COLOR"))).unwrap().to_str().unwrap(),
            "0"
        );
        assert!(!result.fingerprinted_envs.contains_key("FORCE_COLOR"));
    }

    #[test]
    fn test_force_color_passthrough_when_user_opts_in_via_fingerprinted() {
        // If the user lists `FORCE_COLOR` in `env` (fingerprinted), the
        // parent's value passes through and is recorded in the cache key.
        let mut envs = create_test_envs(vec![("FORCE_COLOR", "3")]);
        let env_config = create_env_config(&["FORCE_COLOR"], &[]);

        let result = resolve(&mut envs, &env_config).unwrap();

        assert_eq!(
            envs.get(EnvName::from_ref(OsStr::new("FORCE_COLOR"))).unwrap().to_str().unwrap(),
            "3"
        );
        assert_eq!(result.fingerprinted_envs.get("FORCE_COLOR").copied(), Some(hash("3")));
    }

    #[test]
    fn test_force_color_fallback_finds_parent_value_by_platform_rules() {
        // The parent spells the name in lowercase and the user opts in to
        // passing it through. On Windows that is the same variable, so the
        // fallback must not add a second `FORCE_COLOR`.
        let mut envs = create_test_envs(vec![("force_color", "0")]);
        let env_config = create_env_config(&[], &["force_color"]);

        resolve(&mut envs, &env_config).unwrap();

        let mut envs: Vec<_> = envs
            .iter()
            .map(|(name, value)| (name.inner().to_str().unwrap(), value.to_str().unwrap()))
            .collect();
        envs.sort_unstable();
        if cfg!(windows) {
            assert_eq!(envs, [("force_color", "0")]);
        } else {
            assert_eq!(envs, [("FORCE_COLOR", "1"), ("force_color", "0")]);
        }
    }

    #[test]
    fn test_force_color_fallback_fingerprinted_when_opted_in_but_parent_absent() {
        // User opts in to `FORCE_COLOR` as fingerprinted, but parent has no
        // value. The fallback supplies `1`, and because the fingerprint scan
        // runs after the fallback, `1` is recorded in the cache key — keeping
        // the fingerprint consistent with what the child actually sees.
        let mut envs = create_test_envs(vec![]);
        let env_config = create_env_config(&["FORCE_COLOR"], &[]);

        let result = resolve(&mut envs, &env_config).unwrap();

        assert_eq!(
            envs.get(EnvName::from_ref(OsStr::new("FORCE_COLOR"))).unwrap().to_str().unwrap(),
            "1"
        );
        assert_eq!(result.fingerprinted_envs.get("FORCE_COLOR").copied(), Some(hash("1")));
    }

    #[test]
    #[cfg(unix)]
    fn test_task_envs_stable_ordering() {
        // Create env config with multiple envs
        let env_config = create_env_config(
            &["ZEBRA_VAR", "ALPHA_VAR", "MIDDLE_VAR", "BETA_VAR", "NOT_EXISTS_VAR", "APP?_*"],
            &["PATH", "HOME", "VSCODE_VAR", "OXLINT_*"],
        );

        // Create mock environment variables
        let mock_envs = vec![
            ("ZEBRA_VAR", "zebra_value"),
            ("ALPHA_VAR", "alpha_value"),
            ("MIDDLE_VAR", "middle_value"),
            ("BETA_VAR", "beta_value"),
            ("VSCODE_VAR", "vscode_value"),
            ("APP1_TOKEN", "app1_token"),
            ("APP2_TOKEN", "app2_token"),
            ("APP1_NAME", "app1_value"),
            ("APP2_NAME", "app2_value"),
            ("APP1_PASSWORD", "app1_password"),
            ("OXLINT_TSGOLINT_PATH", "/path/to/oxlint_tsgolint"),
            ("PATH", "/usr/bin"),
            ("HOME", "/home/user"),
        ];

        // Resolve envs multiple times
        let mut envs1 = create_test_envs(mock_envs.clone());
        let mut envs2 = create_test_envs(mock_envs.clone());
        let mut envs3 = create_test_envs(mock_envs.clone());

        let result1 = resolve(&mut envs1, &env_config).unwrap();
        let result2 = resolve(&mut envs2, &env_config).unwrap();
        let result3 = resolve(&mut envs3, &env_config).unwrap();

        // Convert to vecs for comparison (BTreeMap already maintains stable ordering)
        let fingerprinted_envs1: Vec<_> = result1.fingerprinted_envs.iter().collect();
        let fingerprinted_envs2: Vec<_> = result2.fingerprinted_envs.iter().collect();
        let fingerprinted_envs3: Vec<_> = result3.fingerprinted_envs.iter().collect();

        // Verify all resolutions produce the same result
        assert_eq!(fingerprinted_envs1, fingerprinted_envs2);
        assert_eq!(fingerprinted_envs2, fingerprinted_envs3);

        // Verify all expected variables are present
        assert_eq!(fingerprinted_envs1.len(), 9);
        assert!(fingerprinted_envs1.iter().any(|(k, _)| k.as_str() == "ALPHA_VAR"));
        assert!(fingerprinted_envs1.iter().any(|(k, _)| k.as_str() == "BETA_VAR"));
        assert!(fingerprinted_envs1.iter().any(|(k, _)| k.as_str() == "MIDDLE_VAR"));
        assert!(fingerprinted_envs1.iter().any(|(k, _)| k.as_str() == "ZEBRA_VAR"));
        assert!(fingerprinted_envs1.iter().any(|(k, _)| k.as_str() == "APP1_NAME"));
        assert!(fingerprinted_envs1.iter().any(|(k, _)| k.as_str() == "APP2_NAME"));
        assert!(fingerprinted_envs1.iter().any(|(k, _)| k.as_str() == "APP1_PASSWORD"));
        assert!(fingerprinted_envs1.iter().any(|(k, _)| k.as_str() == "APP1_TOKEN"));
        assert!(fingerprinted_envs1.iter().any(|(k, _)| k.as_str() == "APP2_TOKEN"));

        // All fingerprinted env values should be hashed.
        let password = result1.fingerprinted_envs.get("APP1_PASSWORD").unwrap();
        assert_eq!(*password, hash("app1_password"));
        let app_name = result1.fingerprinted_envs.get("APP1_NAME").unwrap();
        assert_eq!(*app_name, hash("app1_value"));

        // Verify untracked envs are present in envs
        assert!(envs1.contains_key(EnvName::from_ref(OsStr::new("VSCODE_VAR"))));
        assert!(envs1.contains_key(EnvName::from_ref(OsStr::new("PATH"))));
        assert!(envs1.contains_key(EnvName::from_ref(OsStr::new("HOME"))));
        assert!(envs1.contains_key(EnvName::from_ref(OsStr::new("OXLINT_TSGOLINT_PATH"))));
    }

    #[test]
    #[cfg(unix)]
    fn test_unix_env_case_sensitive() {
        // Test that Unix environment variable matching is case-sensitive
        // Create env config with envs in different cases
        let env_config = create_env_config(&["TEST_VAR", "test_var", "Test_Var"], &[]);

        // Create mock environment variables with different cases
        let mut envs = create_test_envs(vec![
            ("TEST_VAR", "uppercase"),
            ("test_var", "lowercase"),
            ("Test_Var", "mixed"),
        ]);

        let result = resolve(&mut envs, &env_config).unwrap();
        let fingerprinted_envs = &result.fingerprinted_envs;

        // On Unix, all three should be treated as separate variables
        assert_eq!(
            fingerprinted_envs.len(),
            3,
            "Unix should treat different cases as different variables"
        );

        assert_eq!(fingerprinted_envs.get("TEST_VAR").copied(), Some(hash("uppercase")));
        assert_eq!(fingerprinted_envs.get("test_var").copied(), Some(hash("lowercase")));
        assert_eq!(fingerprinted_envs.get("Test_Var").copied(), Some(hash("mixed")));
    }

    #[test]
    #[cfg(windows)]
    fn test_windows_env_case_insensitive() {
        let env_config = create_env_config(
            &["ZEBRA_VAR", "ALPHA_VAR", "MIDDLE_VAR", "BETA_VAR", "NOT_EXISTS_VAR", "APP?_*"],
            &["Path", "VSCODE_VAR"],
        );

        let mock_envs = vec![
            ("ZEBRA_VAR", "zebra_value"),
            ("ALPHA_VAR", "alpha_value"),
            ("MIDDLE_VAR", "middle_value"),
            ("BETA_VAR", "beta_value"),
            ("VSCODE_VAR", "vscode_value"),
            ("app1_name", "app1_value"),
            ("app2_name", "app2_value"),
            ("Path", "C:\\Windows\\System32"),
        ];

        let mut envs1 = create_test_envs(mock_envs.clone());
        let mut envs2 = create_test_envs(mock_envs.clone());
        let mut envs3 = create_test_envs(mock_envs.clone());

        let result1 = resolve(&mut envs1, &env_config).unwrap();
        let result2 = resolve(&mut envs2, &env_config).unwrap();
        let result3 = resolve(&mut envs3, &env_config).unwrap();

        let fingerprinted_envs1: Vec<_> = result1.fingerprinted_envs.iter().collect();
        let fingerprinted_envs2: Vec<_> = result2.fingerprinted_envs.iter().collect();
        let fingerprinted_envs3: Vec<_> = result3.fingerprinted_envs.iter().collect();

        assert_eq!(fingerprinted_envs1, fingerprinted_envs2);
        assert_eq!(fingerprinted_envs2, fingerprinted_envs3);

        assert_eq!(fingerprinted_envs1.len(), 6);
        assert!(fingerprinted_envs1.iter().any(|(k, _)| k.as_str() == "ALPHA_VAR"));
        assert!(fingerprinted_envs1.iter().any(|(k, _)| k.as_str() == "BETA_VAR"));
        assert!(fingerprinted_envs1.iter().any(|(k, _)| k.as_str() == "MIDDLE_VAR"));
        assert!(fingerprinted_envs1.iter().any(|(k, _)| k.as_str() == "ZEBRA_VAR"));
        assert!(fingerprinted_envs1.iter().any(|(k, _)| k.as_str() == "app1_name"));
        assert!(fingerprinted_envs1.iter().any(|(k, _)| k.as_str() == "app2_name"));

        // Verify untracked envs are present
        assert!(envs1.contains_key(EnvName::from_ref(OsStr::new("VSCODE_VAR"))));
        assert!(envs1.contains_key(EnvName::from_ref(OsStr::new("PATH"))));
    }

    // ============================================
    // New tests for changed/new logic
    // ============================================

    #[test]
    fn test_btreemap_stable_fingerprint() {
        // Verify BTreeMap produces identical ordering regardless of insertion order
        let env_config = create_env_config(&["AAA", "ZZZ", "MMM", "BBB"], &[]);

        // Create envs in different orders
        let mut envs1 =
            create_test_envs(vec![("AAA", "a"), ("ZZZ", "z"), ("MMM", "m"), ("BBB", "b")]);
        let mut envs2 =
            create_test_envs(vec![("ZZZ", "z"), ("BBB", "b"), ("AAA", "a"), ("MMM", "m")]);

        let result1 = resolve(&mut envs1, &env_config).unwrap();
        let result2 = resolve(&mut envs2, &env_config).unwrap();

        // Both should produce identical iteration order due to BTreeMap
        let keys1: Vec<_> = result1.fingerprinted_envs.keys().collect();
        let keys2: Vec<_> = result2.fingerprinted_envs.keys().collect();

        assert_eq!(keys1, keys2);
        // BTreeMap should be sorted alphabetically
        assert_eq!(keys1, vec!["AAA", "BBB", "MMM", "ZZZ"]);
    }

    #[test]
    fn test_untracked_env_names_stored() {
        let env_config = create_env_config(&["BUILD_MODE"], &["PATH", "HOME", "CI"]);

        let mut envs = create_test_envs(vec![
            ("BUILD_MODE", "production"),
            ("PATH", "/usr/bin"),
            ("HOME", "/home/user"),
            ("CI", "true"),
        ]);

        let result = resolve(&mut envs, &env_config).unwrap();

        // Verify untracked_env names are stored
        assert_eq!(result.untracked_env_config.len(), 3);
        assert!(result.untracked_env_config.iter().any(|s| s.as_str() == "PATH"));
        assert!(result.untracked_env_config.iter().any(|s| s.as_str() == "HOME"));
        assert!(result.untracked_env_config.iter().any(|s| s.as_str() == "CI"));
    }

    #[test]
    fn test_envs_mutated_after_resolve() {
        // Include some envs that should be filtered out
        let env_config = create_env_config(&["KEEP_THIS"], &["PASS_THROUGH"]);

        let mut envs = create_test_envs(vec![
            ("KEEP_THIS", "kept"),
            ("PASS_THROUGH", "passed"),
            ("FILTER_OUT", "filtered"),
            ("ANOTHER_FILTERED", "also filtered"),
        ]);

        let _result = resolve(&mut envs, &env_config).unwrap();

        // envs should only contain fingerprinted + untracked envs (plus auto-added ones)
        assert!(envs.contains_key(EnvName::from_ref(OsStr::new("KEEP_THIS"))));
        assert!(envs.contains_key(EnvName::from_ref(OsStr::new("PASS_THROUGH"))));
        assert!(!envs.contains_key(EnvName::from_ref(OsStr::new("FILTER_OUT"))));
        assert!(!envs.contains_key(EnvName::from_ref(OsStr::new("ANOTHER_FILTERED"))));
    }

    #[test]
    #[cfg(unix)]
    fn test_error_env_value_not_valid_unicode() {
        use std::os::unix::ffi::OsStrExt;

        let env_config = create_env_config(&["INVALID_UTF8"], &[]);

        // Create invalid UTF-8 sequence
        let invalid_utf8 = OsStr::from_bytes(&[0xff, 0xfe]);
        let mut envs: FxHashMap<EnvName<Arc<OsStr>>, Arc<OsStr>> = std::iter::once((
            EnvName::new(Arc::from(OsStr::new("INVALID_UTF8"))),
            Arc::from(invalid_utf8),
        ))
        .collect();

        let result = resolve(&mut envs, &env_config);

        assert!(result.is_err());
        match result.unwrap_err() {
            ResolveEnvError::EnvValueIsNotValidUnicode { key, .. } => {
                assert_eq!(key.as_str(), "INVALID_UTF8");
            }
            other @ ResolveEnvError::GlobError { .. } => {
                panic!("Expected EnvValueIsNotValidUnicode, got {other:?}")
            }
        }
    }

    #[test]
    fn test_all_fingerprinted_envs_are_hashed() {
        let env_config = create_env_config(
            &["API_KEY", "MY_SECRET", "AUTH_TOKEN", "DB_PASSWORD", "NORMAL_VAR"],
            &[],
        );

        let mut envs = create_test_envs(vec![
            ("API_KEY", "secret_key_123"),
            ("MY_SECRET", "secret_value"),
            ("AUTH_TOKEN", "token_abc"),
            ("DB_PASSWORD", "password123"),
            ("NORMAL_VAR", "normal_value"),
        ]);

        let result = resolve(&mut envs, &env_config).unwrap();

        assert_eq!(result.fingerprinted_envs.get("API_KEY").copied(), Some(hash("secret_key_123")));
        assert_eq!(result.fingerprinted_envs.get("MY_SECRET").copied(), Some(hash("secret_value")));
        assert_eq!(result.fingerprinted_envs.get("AUTH_TOKEN").copied(), Some(hash("token_abc")));
        assert_eq!(
            result.fingerprinted_envs.get("DB_PASSWORD").copied(),
            Some(hash("password123"))
        );
        assert_eq!(
            result.fingerprinted_envs.get("NORMAL_VAR").copied(),
            Some(hash("normal_value"))
        );
    }

    #[test]
    fn test_playwright_env_untracked() {
        // Verify PLAYWRIGHT_* pattern matches Playwright environment variables
        let env_config = create_env_config(&[], &["PLAYWRIGHT_*"]);

        let mut envs = create_test_envs(vec![
            ("PLAYWRIGHT_BROWSERS_PATH", "/custom/browsers"),
            ("PLAYWRIGHT_SKIP_BROWSER_DOWNLOAD", "1"),
            ("PLAYWRIGHT_CHROMIUM_EXECUTABLE_PATH", "/path/to/chromium"),
            ("OTHER_VAR", "should_be_filtered"),
        ]);

        let _result = resolve(&mut envs, &env_config).unwrap();

        // PLAYWRIGHT_* envs should be passed through
        assert!(envs.contains_key(EnvName::from_ref(OsStr::new("PLAYWRIGHT_BROWSERS_PATH"))));
        assert!(
            envs.contains_key(EnvName::from_ref(OsStr::new("PLAYWRIGHT_SKIP_BROWSER_DOWNLOAD")))
        );
        assert!(
            envs.contains_key(EnvName::from_ref(OsStr::new("PLAYWRIGHT_CHROMIUM_EXECUTABLE_PATH")))
        );
        // Non-matching env should be filtered out
        assert!(!envs.contains_key(EnvName::from_ref(OsStr::new("OTHER_VAR"))));
    }

    #[test]
    fn test_pruned_defaults_filtered_out() {
        let env_config = create_env_config(&[], DEFAULT_UNTRACKED_ENV);

        let mut envs = create_test_envs(vec![
            ("VERCEL", "1"),
            ("VERCEL_ENV", "production"),
            ("NEXT_PUBLIC_API_URL", "https://api.example"),
            ("USE_OUTPUT_FOR_EDGE_FUNCTIONS", "1"),
            ("NOW_BUILDER", "1"),
            ("VC_MICROFRONTENDS_CONFIG_FILE_NAME", "microfrontends.json"),
            ("GITHUB_TOKEN", "ghs_secret"),
            ("GITHUB_ACTIONS", "true"),
            ("ACTIONS_ID_TOKEN_REQUEST_URL", "https://example.com/id-token"),
            ("ACTIONS_ID_TOKEN_REQUEST_TOKEN", "request-token"),
            ("DOCKER_HOST", "unix:///var/run/docker.sock"),
            ("BUILDKIT_PROGRESS", "plain"),
            ("COMPOSE_PROJECT_NAME", "app"),
            ("NPM_TOKEN", "npm_secret"),
            ("VP_REMOTE_CACHE_HEADER_X_TOKEN", "cache-secret"),
            ("RUNNER_OS", "Linux"),
            ("CI", "true"),
        ]);

        let result = resolve(&mut envs, &env_config).unwrap();

        for excluded in [
            "VERCEL",
            "VERCEL_ENV",
            "NEXT_PUBLIC_API_URL",
            "USE_OUTPUT_FOR_EDGE_FUNCTIONS",
            "NOW_BUILDER",
            "VC_MICROFRONTENDS_CONFIG_FILE_NAME",
            "GITHUB_TOKEN",
            "GITHUB_ACTIONS",
            "ACTIONS_ID_TOKEN_REQUEST_URL",
            "ACTIONS_ID_TOKEN_REQUEST_TOKEN",
            "DOCKER_HOST",
            "BUILDKIT_PROGRESS",
            "COMPOSE_PROJECT_NAME",
            "NPM_TOKEN",
            "VP_REMOTE_CACHE_HEADER_X_TOKEN",
        ] {
            assert!(
                !envs.contains_key(EnvName::from_ref(OsStr::new(excluded))),
                "{excluded} should not be passed through by DEFAULT_UNTRACKED_ENV"
            );
        }

        assert!(envs.contains_key(EnvName::from_ref(OsStr::new("RUNNER_OS"))));
        assert!(envs.contains_key(EnvName::from_ref(OsStr::new("CI"))));
        assert!(result.fingerprinted_envs.is_empty());
    }

    #[test]
    fn test_vp_env_not_in_default_untracked_env() {
        let env_config = create_env_config(&[], DEFAULT_UNTRACKED_ENV);

        let mut envs = create_test_envs(vec![
            ("VP_HOME", "/tmp/vp-home"),
            ("VP_VERSION", "1.0.0"),
            ("VP_REMOTE_CACHE_URL", "https://cache.example/projects/test"),
            ("VP_REMOTE_CACHE_HEADER_AUTHORIZATION", "Bearer secret"),
        ]);

        let result = resolve(&mut envs, &env_config).unwrap();

        assert!(!envs.contains_key(EnvName::from_ref(OsStr::new("VP_HOME"))));
        assert!(!envs.contains_key(EnvName::from_ref(OsStr::new("VP_VERSION"))));
        assert!(!envs.contains_key(EnvName::from_ref(OsStr::new("VP_REMOTE_CACHE_URL"))));
        assert!(
            !envs.contains_key(EnvName::from_ref(OsStr::new(
                "VP_REMOTE_CACHE_HEADER_AUTHORIZATION"
            )))
        );
        assert!(result.fingerprinted_envs.is_empty());
    }

    /// The envs passed on and the fingerprints, or the error, as text.
    fn outcome(
        envs: &FxHashMap<EnvName<Arc<OsStr>>, Arc<OsStr>>,
        env_config: &EnvConfig,
        glob_sets: &EnvGlobSets,
    ) -> Str {
        let mut envs = envs.clone();
        match EnvFingerprints::resolve(&mut envs, env_config, glob_sets) {
            Ok(fingerprints) => {
                vt_str::format!("{:?} {fingerprints:?}", envs.iter().collect::<BTreeMap<_, _>>())
            }
            // Debug, unlike Display, shows the pattern of a glob error.
            Err(error) => vt_str::format!("{error:?}"),
        }
    }

    /// Whatever was resolved before with the same `EnvGlobSets`, a resolve gives what it gives
    /// with a new one. The configs differ from each other in one respect at a time: which list a
    /// pattern is in, a `!`, the case, and what follows a shared start.
    #[test]
    fn shared_glob_sets_do_not_change_results() {
        let configs = [
            create_env_config(&[], &[]),
            create_env_config(&[], &["PATH"]),
            create_env_config(&["PATH"], &[]),
            create_env_config(&["PATH"], &["PATH"]),
            create_env_config(&["VITE_*"], &["PATH"]),
            create_env_config(&["PATH"], &["VITE_*"]),
            create_env_config(&["vite_*"], &["PATH"]),
            create_env_config(&["VITE_*", "!VITE_SECRET"], &["PATH"]),
            create_env_config(&["VITE_*"], &["PATH", "!VITE_SECRET"]),
            create_env_config(&["VITE_*", "VITE_SECRET"], &["PATH"]),
            create_env_config(&["!VITE_SECRET"], &["PATH"]),
            create_env_config(&["VITE_?"], &["PATH"]),
            create_env_config(&["VITE_{A,SECRET}"], &["PATH"]),
            create_env_config(&["VITE_[A"], &["PATH"]),
            create_env_config(&["PATH"], &["VITE_[A"]),
            create_env_config(&["VITE_[A"], &["VITE_{A"]),
            create_env_config(&["!VITE_[A"], &["PATH"]),
        ];
        let envs = [
            create_test_envs(vec![("PATH", "/bin"), ("VITE_A", "1"), ("VITE_SECRET", "s")]),
            // As with a `VITE_A=2` prefix, and in another package.
            create_test_envs(vec![("PATH", "/pkg:/bin"), ("VITE_A", "2"), ("VITE_SECRET", "s")]),
            create_test_envs(vec![("Path", "/bin"), ("Vite_A", "1"), ("OTHER", "o")]),
            create_test_envs(vec![]),
        ];
        let shared = EnvGlobSets::default();
        // The second round finds every set that compiles.
        for _ in 0..2 {
            for env_config in &configs {
                for envs in &envs {
                    assert_eq!(
                        outcome(envs, env_config, &shared),
                        outcome(envs, env_config, &EnvGlobSets::default()),
                        "{env_config:?} {envs:?}"
                    );
                }
            }
        }
    }

    /// Equal lists share a compiled set, in whatever order their hash sets yield them.
    #[test]
    fn equal_pattern_lists_are_compiled_once() {
        let glob_sets = EnvGlobSets::default();
        let patterns = ["VITE_*", "!VITE_SECRET", "PATH"].map(Str::from);
        let compiled = glob_sets.get(patterns.iter()).unwrap();
        assert!(Rc::ptr_eq(&compiled, &glob_sets.get(patterns.iter().rev()).unwrap()));
        assert!(!Rc::ptr_eq(&compiled, &glob_sets.get(patterns[..2].iter()).unwrap()));
    }
}
