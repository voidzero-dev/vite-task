pub mod remote_cache;
pub mod user;

use std::{cell::RefCell, collections::BTreeSet, rc::Rc, sync::Arc};

use hashbrown::hash_map::EntryRef;
pub use remote_cache::{
    HeaderName, InvalidHeaderNameError, InvalidHeaderValueError, ResolveGlobalCacheConfigError,
    ResolvedGlobalRemoteCacheConfig, Secret, validate_header_value,
};
use rustc_hash::{FxBuildHasher, FxHashSet};
use serde::Serialize;
pub use user::{
    AutoTracking, Command, EnabledCacheConfig, GlobWithBase, InputBase, ResolvedGlobalCacheConfig,
    UserCacheConfig, UserDependencyType, UserDependsOnEntry, UserDependsOnFrom,
    UserGlobalCacheConfig, UserInputEntry, UserInputsConfig, UserOutputEntry,
    UserPackageDependency, UserRunConfig, UserTaskConfig, UserTaskDefinition,
};
use vt_glob::path::PathGlobError;
use vt_path::AbsolutePath;
use vt_str::Str;
use wincode::{SchemaRead, SchemaWrite};

use crate::config::user::UserTaskOptions;

/// Task configuration resolved from `package.json` scripts and/or `vite.config.ts` tasks,
/// without considering external factors like additional args from cli or environment variables.
///
/// It should resolve as much as possible to the final form to save duplicated work when it's further resolved into a spawnable command later.
/// but must be independent of external factors.
///
/// For example, `cwd` is resolved to absolute ones (no external factor can change it),
/// but `command` is not parsed into program and args yet because environment variables in it may need to be expanded.
///
/// `depends_on` is not included here because it's represented by the edges of the task graph.
#[derive(Debug, Serialize)]
pub struct ResolvedTaskConfig {
    /// The command or commands to run for this task.
    ///
    /// Commands may contain environment variables that need to be expanded later.
    pub commands: Arc<[Str]>,

    pub resolved_options: ResolvedTaskOptions,
}

#[derive(Debug, Serialize)]
pub struct ResolvedTaskOptions {
    /// The working directory for the task
    pub cwd: Arc<AbsolutePath>,
    /// Cache-related config. None means caching is disabled.
    pub cache_config: Option<CacheConfig>,
}

impl ResolvedTaskOptions {
    /// Resolves from user-defined options and the directory path where the options are defined.
    /// For user-defined tasks or scripts in package.json, `dir` is the package directory
    /// For synthetic tasks, `dir` is the cwd of the original command (e.g. the cwd of `vp lint`).
    ///
    /// # Errors
    ///
    /// Returns [`ResolveTaskConfigError`] if a glob pattern is invalid or resolves
    /// outside the workspace root.
    pub fn resolve(
        user_options: UserTaskOptions,
        dir: &Arc<AbsolutePath>,
        workspace_root: &AbsolutePath,
        glob_resolver: &GlobResolver,
        extra_untracked_env: &[Str],
    ) -> Result<Self, ResolveTaskConfigError> {
        let cwd: Arc<AbsolutePath> = match user_options.cwd_relative_to_package {
            Some(ref cwd) if !cwd.as_str().is_empty() => dir.join(cwd).into(),
            _ => Arc::clone(dir),
        };
        let cache_config = match user_options.cache_config.unwrap_or_default().into_enabled() {
            None => None,
            Some(enabled_cache_config) => {
                let mut untracked_env: FxHashSet<Str> =
                    enabled_cache_config.untracked_env.unwrap_or_default().into_iter().collect();
                untracked_env.extend(DEFAULT_UNTRACKED_ENV.iter().copied().map(Str::from));
                untracked_env.extend(extra_untracked_env.iter().cloned());

                let input_config = ResolvedGlobConfig::from_user_config(
                    enabled_cache_config.input.as_ref(),
                    dir,
                    workspace_root,
                    glob_resolver,
                )?;

                let output_config = ResolvedGlobConfig::from_user_output_config(
                    enabled_cache_config.output.as_ref(),
                    dir,
                    workspace_root,
                    glob_resolver,
                )?;

                Some(CacheConfig {
                    remote_cache_allowed: enabled_cache_config.remote.unwrap_or(true),
                    env_config: EnvConfig {
                        fingerprinted_envs: enabled_cache_config
                            .env
                            .map_or_default(|e| e.into_vec().into_iter().collect()),
                        untracked_env,
                    },
                    input_config,
                    output_config,
                })
            }
        };
        Ok(Self { cwd, cache_config })
    }
}

#[derive(Debug, Clone, Serialize)]
pub struct CacheConfig {
    /// Whether the task's `cache.remote` allows remote caching. An execution uses
    /// the remote cache only if its `vp run` level also resolves one.
    pub remote_cache_allowed: bool,
    pub env_config: EnvConfig,
    pub input_config: ResolvedGlobConfig,
    pub output_config: ResolvedGlobConfig,
}

/// Resolved input configuration for cache fingerprinting.
///
/// This is the normalized form after parsing user config.
/// - `includes_auto`: Whether automatic file tracking is enabled
/// - `positive_globs`: Glob patterns for files to include (without `!` prefix)
/// - `negative_globs`: Glob patterns for files to exclude (without `!` prefix)
#[derive(Debug, Clone, PartialEq, Eq, Serialize, SchemaWrite, SchemaRead)]
pub struct ResolvedGlobConfig {
    /// Whether automatic file tracking is enabled
    pub includes_auto: bool,

    /// Positive glob patterns (files to include), relative to the workspace root.
    /// Sorted for deterministic cache keys.
    pub positive_globs: BTreeSet<Str>,

    /// Negative glob patterns (files to exclude, without the `!` prefix), relative to the workspace root.
    /// Sorted for deterministic cache keys.
    pub negative_globs: BTreeSet<Str>,
}

impl ResolvedGlobConfig {
    /// Default configuration: auto-inference enabled, no explicit patterns
    #[must_use]
    pub const fn default_auto() -> Self {
        Self {
            includes_auto: true,
            positive_globs: BTreeSet::new(),
            negative_globs: BTreeSet::new(),
        }
    }

    /// Resolve from user configuration, making glob patterns workspace-root-relative.
    ///
    /// - `None`: defaults to auto-inference (`[{auto: true}]`)
    /// - `Some([])`: no inputs, inference disabled
    /// - `Some([...])`: explicit patterns resolved to workspace-root-relative
    ///
    /// # Errors
    ///
    /// Returns [`ResolveTaskConfigError`] if a glob pattern is invalid or resolves
    /// outside the workspace root.
    pub fn from_user_config(
        user_inputs: Option<&UserInputsConfig>,
        package_dir: &AbsolutePath,
        workspace_root: &AbsolutePath,
        glob_resolver: &GlobResolver,
    ) -> Result<Self, ResolveTaskConfigError> {
        let Some(entries) = user_inputs else {
            // None means default to auto-inference
            return Ok(Self::default_auto());
        };

        let mut includes_auto = false;
        let mut positive_globs = BTreeSet::new();
        let mut negative_globs = BTreeSet::new();

        for entry in entries {
            match entry {
                UserInputEntry::Auto(AutoTracking { auto: true }) => includes_auto = true,
                UserInputEntry::Auto(AutoTracking { auto: false }) => {} // Ignore {auto: false}
                UserInputEntry::Glob(pattern) => {
                    Self::insert_glob(
                        pattern.as_str(),
                        package_dir,
                        workspace_root,
                        glob_resolver,
                        &mut positive_globs,
                        &mut negative_globs,
                    )?;
                }
                UserInputEntry::GlobWithBase(GlobWithBase { pattern, base }) => {
                    let base_dir = match base {
                        InputBase::Package => package_dir,
                        InputBase::Workspace => workspace_root,
                    };
                    Self::insert_glob(
                        pattern.as_str(),
                        base_dir,
                        workspace_root,
                        glob_resolver,
                        &mut positive_globs,
                        &mut negative_globs,
                    )?;
                }
            }
        }

        Ok(Self { includes_auto, positive_globs, negative_globs })
    }

    /// Resolve from user output configuration, making glob patterns workspace-root-relative.
    ///
    /// Unlike [`Self::from_user_config`], `None` defaults to automatic output
    /// tracking while `Some([])` disables output archiving.
    ///
    /// # Errors
    ///
    /// Returns [`ResolveTaskConfigError`] if a glob pattern is invalid or resolves
    /// outside the workspace root.
    pub fn from_user_output_config(
        user_outputs: Option<&Vec<UserOutputEntry>>,
        package_dir: &AbsolutePath,
        workspace_root: &AbsolutePath,
        glob_resolver: &GlobResolver,
    ) -> Result<Self, ResolveTaskConfigError> {
        let mut positive_globs = BTreeSet::new();
        let mut negative_globs = BTreeSet::new();
        let mut includes_auto = false;

        let Some(entries) = user_outputs else {
            return Ok(Self::default_auto());
        };

        for entry in entries {
            match entry {
                UserOutputEntry::Glob(pattern) => {
                    Self::insert_glob(
                        pattern.as_str(),
                        package_dir,
                        workspace_root,
                        glob_resolver,
                        &mut positive_globs,
                        &mut negative_globs,
                    )?;
                }
                UserOutputEntry::GlobWithBase(GlobWithBase { pattern, base }) => {
                    let base_dir = match base {
                        InputBase::Package => package_dir,
                        InputBase::Workspace => workspace_root,
                    };
                    Self::insert_glob(
                        pattern.as_str(),
                        base_dir,
                        workspace_root,
                        glob_resolver,
                        &mut positive_globs,
                        &mut negative_globs,
                    )?;
                }
                UserOutputEntry::Auto(AutoTracking { auto: true }) => includes_auto = true,
                UserOutputEntry::Auto(AutoTracking { auto: false }) => {}
            }
        }

        Ok(Self { includes_auto, positive_globs, negative_globs })
    }

    /// Insert a glob pattern into the appropriate set (positive or negative),
    /// resolving it relative to the given base directory. Leading `!`s negate
    /// it when they are odd in number, as [`vt_glob::path::split_prefix`]
    /// reads them.
    fn insert_glob(
        pattern: &str,
        base_dir: &AbsolutePath,
        workspace_root: &AbsolutePath,
        glob_resolver: &GlobResolver,
        positive_globs: &mut BTreeSet<Str>,
        negative_globs: &mut BTreeSet<Str>,
    ) -> Result<(), ResolveTaskConfigError> {
        let (negated, resolved) = glob_resolver.resolve(pattern, base_dir, workspace_root)?;
        if negated { negative_globs } else { positive_globs }.insert(resolved);
        Ok(())
    }
}

/// Resolves cache glob patterns to be workspace-root-relative, parsing each distinct pattern once.
///
/// Partitioning a pattern parses it to check it, and only the partition's text is kept here.
/// The partition depends on the pattern alone, while workspaces repeat the same patterns across
/// packages and tasks, so loading a task graph would otherwise parse the same patterns thousands
/// of times.
///
/// Pass one by reference to every resolve that should share the cache. It is neither `Send` nor
/// `Sync`, so its cache needs no lock.
#[derive(Debug, Default)]
pub struct GlobResolver {
    partitioned: RefCell<hashbrown::HashMap<Str, Rc<PartitionedGlob>, FxBuildHasher>>,
}

impl GlobResolver {
    /// Resolve a single glob pattern to be workspace-root-relative, and say
    /// whether it is negated. The resolved pattern has no leading `!`.
    ///
    /// The algorithm:
    /// 1. Split off the negation; partition the rest into an invariant prefix and a variant part
    /// 2. Join the invariant prefix with `package_dir` and clean the path
    /// 3. Strip the `workspace_root` prefix from the cleaned path
    /// 4. Re-escape the stripped prefix and rejoin with the variant
    fn resolve(
        &self,
        pattern: &str,
        package_dir: &AbsolutePath,
        workspace_root: &AbsolutePath,
    ) -> Result<(bool, Str), ResolveTaskConfigError> {
        // A trailing `/` is shorthand for all files under that directory
        let expanded: Str;
        let pattern = if pattern.ends_with('/') {
            expanded = vt_str::format!("{pattern}**");
            expanded.as_str()
        } else {
            pattern
        };

        let partitioned = self.partition(pattern)?;

        let joined = package_dir.join(partitioned.invariant_prefix.as_str()).clean();
        let stripped = joined.strip_prefix(workspace_root).map_err(|_| {
            ResolveTaskConfigError::GlobOutsideWorkspace { pattern: Str::from(pattern) }
        })?;

        // Re-escape the prefix path for use in a glob pattern
        let stripped = stripped.ok_or_else(|| ResolveTaskConfigError::GlobOutsideWorkspace {
            pattern: Str::from(pattern),
        })?;

        let escaped_prefix = vt_glob::path::escape(stripped.as_str());

        let result = match &partitioned.variant {
            Some(variant_glob) if escaped_prefix.is_empty() => variant_glob.clone(),
            Some(variant_glob) => vt_str::format!("{escaped_prefix}/{variant_glob}"),
            None if escaped_prefix.is_empty() => Str::from("**"),
            None => Str::from(escaped_prefix.as_ref()),
        };

        Ok((partitioned.negated, result))
    }

    /// Parse and partition `pattern`, at most once per distinct pattern.
    fn partition(&self, pattern: &str) -> Result<Rc<PartitionedGlob>, ResolveTaskConfigError> {
        let mut partitioned = self.partitioned.borrow_mut();
        // `entry_ref` hashes the pattern once and builds the owned key only for a new pattern.
        let partition = match partitioned.entry_ref(pattern) {
            EntryRef::Occupied(entry) => entry.into_mut(),
            EntryRef::Vacant(entry) => {
                let split = vt_glob::path::split_prefix(pattern)
                    .map_err(|source| ResolveTaskConfigError::InvalidGlob(Box::new(source)))?;
                // `str` owns into `String`, not `Str`, so pass the key explicitly.
                entry.insert_with_key(
                    Str::from(pattern),
                    Rc::new(PartitionedGlob {
                        negated: split.negated,
                        invariant_prefix: Str::from(split.prefix.as_ref()),
                        variant: (!split.rest.is_empty()).then(|| Str::from(split.rest.as_ref())),
                    }),
                )
            }
        };
        Ok(Rc::clone(partition))
    }
}

/// A glob pattern split into its negation, its literal prefix and the glob that follows it.
#[derive(Debug)]
struct PartitionedGlob {
    negated: bool,
    invariant_prefix: Str,
    variant: Option<Str>,
}

#[derive(Debug, Clone, Serialize)]
pub struct EnvConfig {
    /// environment variable names to be fingerprinted and passed to the task, with defaults populated
    pub fingerprinted_envs: FxHashSet<Str>,
    /// environment variable names to be passed to the task without fingerprinting, with defaults populated
    pub untracked_env: FxHashSet<Str>,
}

#[derive(Debug, thiserror::Error)]
pub enum ResolveTaskConfigError {
    /// A glob pattern resolves to a path outside the workspace root
    #[error("glob pattern '{pattern}' resolves outside the workspace root")]
    GlobOutsideWorkspace { pattern: Str },

    /// A glob pattern is invalid
    #[error(transparent)]
    InvalidGlob(Box<PathGlobError>),
}

impl ResolvedTaskConfig {
    /// Resolve from package.json script only (no config entry for this task).
    ///
    /// Always resolves with caching enabled (default settings).
    /// The global cache config is applied at plan time, not here.
    ///
    /// # Errors
    ///
    /// Returns [`ResolveTaskConfigError`] if glob resolution fails.
    pub fn resolve_package_json_script(
        package_dir: &Arc<AbsolutePath>,
        package_json_script: &str,
        workspace_root: &AbsolutePath,
        glob_resolver: &GlobResolver,
        extra_untracked_env: &[Str],
    ) -> Result<Self, ResolveTaskConfigError> {
        Ok(Self {
            commands: vec![package_json_script.into()].into(),
            resolved_options: ResolvedTaskOptions::resolve(
                UserTaskOptions::default(),
                package_dir,
                workspace_root,
                glob_resolver,
                extra_untracked_env,
            )?,
        })
    }

    /// Resolves from user config and package dir.
    ///
    /// # Errors
    ///
    /// Returns [`ResolveTaskConfigError`] if glob resolution fails.
    pub fn resolve(
        user_config: UserTaskConfig,
        package_dir: &Arc<AbsolutePath>,
        workspace_root: &AbsolutePath,
        glob_resolver: &GlobResolver,
        extra_untracked_env: &[Str],
    ) -> Result<Self, ResolveTaskConfigError> {
        let UserTaskConfig { command, options, top_level_cache_fields: _ } = user_config;
        let commands = match command {
            Command::Single(command) => Arc::from([command]),
            Command::Array(commands) => commands,
        };
        Ok(Self {
            commands,
            resolved_options: ResolvedTaskOptions::resolve(
                options,
                package_dir,
                workspace_root,
                glob_resolver,
                extra_untracked_env,
            )?,
        })
    }
}

// Exact matches for common environment variables
// Referenced from Turborepo's implementation:
// https://github.com/vercel/turborepo/blob/06ba8e2f7b8d7c7ff99edff7114e2584713e18c4/crates/turborepo-env/src/lib.rs#L20
#[doc(hidden)] // exported for redacting snapshots in tests
pub const DEFAULT_UNTRACKED_ENV: &[&str] = &[
    // System and shell
    "HOME",
    "USER",
    "TZ",
    "LANG",
    "SHELL",
    "PWD",
    "PATH",
    // Linux/X11 session
    "XDG_RUNTIME_DIR",
    "XAUTHORITY",
    "DBUS_SESSION_BUS_ADDRESS",
    // CI/CD environments
    "CI",
    // Node.js specific
    "NODE_OPTIONS",
    "COREPACK_*",
    "NPM_CONFIG_STORE_DIR",
    "PNPM_HOME",
    // Library paths
    "LD_LIBRARY_PATH",
    "LD_PRELOAD",
    "DYLD_FALLBACK_LIBRARY_PATH",
    "DYLD_INSERT_LIBRARIES",
    "LIBPATH",
    // Terminal/display
    //
    // No color-related vars are included by default. The planner ensures
    // `FORCE_COLOR=1` is set on the child after env resolution (as a fallback
    // when neither the parent env nor task config provides one), so cached
    // output is always colored. The reporter strips colors at the writer
    // level when the user's terminal cannot render them. Users wanting to
    // pass through `NO_COLOR`, `COLORTERM`, `TERM`, `TERM_PROGRAM`, or
    // override `FORCE_COLOR` can opt in via a task's `env`/`untrackedEnv`.
    "DISPLAY",
    // Temporary directories
    "TMP",
    "TEMP",
    // GitHub Actions
    "RUNNER_*",
    // Windows specific
    "APPDATA",
    // Node's compile cache uses LOCALAPPDATA to pick its cache directory
    // on Windows. Without it the cache lands inside the workspace and
    // breaks every cached task that opts into the compile cache. See
    // the `node_compile_cache_outside_workspace` e2e fixture.
    "LOCALAPPDATA",
    "PROGRAMDATA",
    "SYSTEMROOT",
    "SYSTEMDRIVE",
    "USERPROFILE",
    "HOMEDRIVE",
    "HOMEPATH",
    "WINDIR",
    "PATHEXT",
    "ProgramFiles",
    "ProgramFiles[(]x86[)]", // Parens escaped for glob syntax (Turborepo uses literal `ProgramFiles(x86)`)
    // IDE specific (exact matches)
    "ELECTRON_RUN_AS_NODE",
    "JB_INTERPRETER",
    "_JETBRAINS_TEST_RUNNER_RUN_SCOPE_TYPE",
    "JB_IDE_*",
    // VSCode specific
    "VSCODE_*",
    // Playwright specific
    "PLAYWRIGHT_*",
];

#[cfg(test)]
mod tests {
    use vt_path::AbsolutePathBuf;

    use super::*;

    fn test_paths() -> (AbsolutePathBuf, AbsolutePathBuf) {
        if cfg!(windows) {
            (
                AbsolutePathBuf::new("C:\\workspace\\packages\\my-pkg".into()).unwrap(),
                AbsolutePathBuf::new("C:\\workspace".into()).unwrap(),
            )
        } else {
            (
                AbsolutePathBuf::new("/workspace/packages/my-pkg".into()).unwrap(),
                AbsolutePathBuf::new("/workspace".into()).unwrap(),
            )
        }
    }

    /// Resolves `user_inputs` with a fresh [`GlobResolver`].
    fn resolve_inputs(
        user_inputs: Option<&UserInputsConfig>,
        package_dir: &AbsolutePath,
        workspace_root: &AbsolutePath,
    ) -> Result<ResolvedGlobConfig, ResolveTaskConfigError> {
        ResolvedGlobConfig::from_user_config(
            user_inputs,
            package_dir,
            workspace_root,
            &GlobResolver::default(),
        )
    }

    #[test]
    fn test_resolved_input_config_default_auto() {
        let config = ResolvedGlobConfig::default_auto();
        assert!(config.includes_auto);
        assert!(config.positive_globs.is_empty());
        assert!(config.negative_globs.is_empty());
    }

    #[test]
    fn test_resolved_input_config_from_none() {
        let (pkg, ws) = test_paths();
        // None means default to auto-inference
        let config = resolve_inputs(None, &pkg, &ws).unwrap();
        assert!(config.includes_auto);
        assert!(config.positive_globs.is_empty());
        assert!(config.negative_globs.is_empty());
    }

    #[test]
    fn test_resolved_input_config_empty_array() {
        let (pkg, ws) = test_paths();
        // Empty array means no inputs, inference disabled
        let user_inputs = vec![];
        let config = resolve_inputs(Some(&user_inputs), &pkg, &ws).unwrap();
        assert!(!config.includes_auto);
        assert!(config.positive_globs.is_empty());
        assert!(config.negative_globs.is_empty());
    }

    #[test]
    fn test_resolved_input_config_auto_only() {
        let (pkg, ws) = test_paths();
        let user_inputs = vec![UserInputEntry::Auto(AutoTracking { auto: true })];
        let config = resolve_inputs(Some(&user_inputs), &pkg, &ws).unwrap();
        assert!(config.includes_auto);
        assert!(config.positive_globs.is_empty());
        assert!(config.negative_globs.is_empty());
    }

    #[test]
    fn test_resolved_input_config_auto_false_ignored() {
        let (pkg, ws) = test_paths();
        let user_inputs = vec![UserInputEntry::Auto(AutoTracking { auto: false })];
        let config = resolve_inputs(Some(&user_inputs), &pkg, &ws).unwrap();
        assert!(!config.includes_auto);
        assert!(config.positive_globs.is_empty());
        assert!(config.negative_globs.is_empty());
    }

    #[test]
    fn test_resolved_input_config_globs_only() {
        let (pkg, ws) = test_paths();
        // Globs without auto means inference disabled
        let user_inputs = vec![
            UserInputEntry::Glob("src/**/*.ts".into()),
            UserInputEntry::Glob("package.json".into()),
        ];
        let config = resolve_inputs(Some(&user_inputs), &pkg, &ws).unwrap();
        assert!(!config.includes_auto);
        assert_eq!(config.positive_globs.len(), 2);
        // Globs should now be workspace-root-relative
        assert!(config.positive_globs.contains("packages/my-pkg/src/**/*.ts"));
        assert!(config.positive_globs.contains("packages/my-pkg/package.json"));
        assert!(config.negative_globs.is_empty());
    }

    #[test]
    fn test_resolved_input_config_negative_globs() {
        let (pkg, ws) = test_paths();
        let user_inputs = vec![
            UserInputEntry::Glob("src/**".into()),
            UserInputEntry::Glob("!src/**/*.test.ts".into()),
        ];
        let config = resolve_inputs(Some(&user_inputs), &pkg, &ws).unwrap();
        assert!(!config.includes_auto);
        assert_eq!(config.positive_globs.len(), 1);
        assert!(config.positive_globs.contains("packages/my-pkg/src/**"));
        assert_eq!(config.negative_globs.len(), 1);
        assert!(config.negative_globs.contains("packages/my-pkg/src/**/*.test.ts"));
    }

    #[test]
    fn test_resolved_input_config_leading_bangs_cancel_in_pairs() {
        let (pkg, ws) = test_paths();
        let user_inputs = vec![
            UserInputEntry::Glob("!!src/**".into()),
            UserInputEntry::Glob("!!!src/gen/**".into()),
            // `\!` names a leading `!`.
            UserInputEntry::Glob("!\\!keep".into()),
        ];
        let config = resolve_inputs(Some(&user_inputs), &pkg, &ws).unwrap();
        assert_eq!(config.positive_globs.len(), 1);
        assert!(config.positive_globs.contains("packages/my-pkg/src/**"));
        assert_eq!(config.negative_globs.len(), 2);
        assert!(config.negative_globs.contains("packages/my-pkg/src/gen/**"));
        assert!(config.negative_globs.contains("packages/my-pkg/!keep"));

        // At the workspace root the `!` leads the resolved glob, so it stays
        // escaped.
        let config = resolve_inputs(Some(&user_inputs), &ws, &ws).unwrap();
        assert!(config.negative_globs.contains("\\!keep"));
    }

    #[test]
    fn test_resolved_input_config_mixed() {
        let (pkg, ws) = test_paths();
        let user_inputs = vec![
            UserInputEntry::Glob("package.json".into()),
            UserInputEntry::Auto(AutoTracking { auto: true }),
            UserInputEntry::Glob("!node_modules/**".into()),
        ];
        let config = resolve_inputs(Some(&user_inputs), &pkg, &ws).unwrap();
        assert!(config.includes_auto);
        assert_eq!(config.positive_globs.len(), 1);
        assert!(config.positive_globs.contains("packages/my-pkg/package.json"));
        assert_eq!(config.negative_globs.len(), 1);
        assert!(config.negative_globs.contains("packages/my-pkg/node_modules/**"));
    }

    #[test]
    fn test_resolved_input_config_globs_with_auto() {
        let (pkg, ws) = test_paths();
        // Globs with auto keeps inference enabled
        let user_inputs = vec![
            UserInputEntry::Glob("src/**/*.ts".into()),
            UserInputEntry::Auto(AutoTracking { auto: true }),
        ];
        let config = resolve_inputs(Some(&user_inputs), &pkg, &ws).unwrap();
        assert!(config.includes_auto);
    }

    #[test]
    fn test_resolved_input_config_dotdot_resolution() {
        let (pkg, ws) = test_paths();
        let user_inputs = vec![UserInputEntry::Glob("../shared/src/**".into())];
        let config = resolve_inputs(Some(&user_inputs), &pkg, &ws).unwrap();
        assert_eq!(config.positive_globs.len(), 1);
        assert!(
            config.positive_globs.contains("packages/shared/src/**"),
            "expected 'packages/shared/src/**', got {:?}",
            config.positive_globs
        );
    }

    #[test]
    fn test_resolved_input_config_same_pattern_in_two_packages() {
        // A resolver parses a pattern once; each package still resolves it against its own
        // directory, and the workspace check still applies to each use.
        let (pkg, ws) = test_paths();
        let other = pkg.parent().unwrap().join("other-pkg");
        let globs = GlobResolver::default();
        let user_inputs = vec![UserInputEntry::Glob("src/**".into())];
        let own =
            ResolvedGlobConfig::from_user_config(Some(&user_inputs), &pkg, &ws, &globs).unwrap();
        let from_other =
            ResolvedGlobConfig::from_user_config(Some(&user_inputs), &other, &ws, &globs).unwrap();
        assert!(own.positive_globs.contains("packages/my-pkg/src/**"), "{:?}", own.positive_globs);
        assert!(
            from_other.positive_globs.contains("packages/other-pkg/src/**"),
            "{:?}",
            from_other.positive_globs
        );
        let user_inputs = vec![UserInputEntry::Glob("../../../outside/**".into())];
        assert!(
            ResolvedGlobConfig::from_user_config(Some(&user_inputs), &pkg, &ws, &globs).is_err()
        );
        assert!(
            ResolvedGlobConfig::from_user_config(Some(&user_inputs), &other, &ws, &globs).is_err()
        );
    }

    #[test]
    fn test_resolved_input_config_outside_workspace_error() {
        let (pkg, ws) = test_paths();
        let user_inputs = vec![UserInputEntry::Glob("../../../outside/**".into())];
        let result = resolve_inputs(Some(&user_inputs), &pkg, &ws);
        assert!(result.is_err());
        assert!(matches!(result.unwrap_err(), ResolveTaskConfigError::GlobOutsideWorkspace { .. }));
    }

    #[test]
    fn test_resolved_input_config_glob_with_workspace_base() {
        let (pkg, ws) = test_paths();
        let user_inputs = vec![UserInputEntry::GlobWithBase(GlobWithBase {
            pattern: "configs/tsconfig.json".into(),
            base: InputBase::Workspace,
        })];
        let config = resolve_inputs(Some(&user_inputs), &pkg, &ws).unwrap();
        assert!(!config.includes_auto);
        assert_eq!(config.positive_globs.len(), 1);
        // Workspace-base: should NOT have the package prefix
        assert!(
            config.positive_globs.contains("configs/tsconfig.json"),
            "expected 'configs/tsconfig.json', got {:?}",
            config.positive_globs
        );
    }

    #[test]
    fn test_resolved_input_config_negative_glob_with_workspace_base() {
        let (pkg, ws) = test_paths();
        let user_inputs = vec![UserInputEntry::GlobWithBase(GlobWithBase {
            pattern: "!dist/**".into(),
            base: InputBase::Workspace,
        })];
        let config = resolve_inputs(Some(&user_inputs), &pkg, &ws).unwrap();
        assert_eq!(config.negative_globs.len(), 1);
        assert!(
            config.negative_globs.contains("dist/**"),
            "expected 'dist/**', got {:?}",
            config.negative_globs
        );
    }

    #[test]
    fn test_resolved_input_config_glob_with_package_base_explicit() {
        let (pkg, ws) = test_paths();
        // Explicit "package" base should behave same as bare string
        let user_inputs = vec![UserInputEntry::GlobWithBase(GlobWithBase {
            pattern: "src/**/*.ts".into(),
            base: InputBase::Package,
        })];
        let config = resolve_inputs(Some(&user_inputs), &pkg, &ws).unwrap();
        assert_eq!(config.positive_globs.len(), 1);
        assert!(
            config.positive_globs.contains("packages/my-pkg/src/**/*.ts"),
            "expected 'packages/my-pkg/src/**/*.ts', got {:?}",
            config.positive_globs
        );
    }

    #[test]
    fn test_resolved_input_config_mixed_bases() {
        let (pkg, ws) = test_paths();
        let user_inputs = vec![
            UserInputEntry::Glob("src/**".into()),
            UserInputEntry::GlobWithBase(GlobWithBase {
                pattern: "configs/**".into(),
                base: InputBase::Workspace,
            }),
            UserInputEntry::Auto(AutoTracking { auto: true }),
            UserInputEntry::GlobWithBase(GlobWithBase {
                pattern: "!dist/**".into(),
                base: InputBase::Workspace,
            }),
        ];
        let config = resolve_inputs(Some(&user_inputs), &pkg, &ws).unwrap();
        assert!(config.includes_auto);
        assert_eq!(config.positive_globs.len(), 2);
        assert!(config.positive_globs.contains("packages/my-pkg/src/**"));
        assert!(config.positive_globs.contains("configs/**"));
        assert_eq!(config.negative_globs.len(), 1);
        assert!(config.negative_globs.contains("dist/**"));
    }

    #[test]
    fn test_resolved_task_options_includes_extra_untracked_env() {
        let (pkg, ws) = test_paths();
        let pkg_arc: Arc<AbsolutePath> = pkg.into();
        let extra = [Str::from("VP_HOME"), Str::from("EMBEDDER_*")];
        let options = UserTaskOptions {
            cache_config: Some(UserCacheConfig::with_config(EnabledCacheConfig {
                untracked_env: Some(vec![Str::from("USER_UNTRACKED")]),
                ..EnabledCacheConfig::default()
            })),
            ..UserTaskOptions::default()
        };

        let resolved =
            ResolvedTaskOptions::resolve(options, &pkg_arc, &ws, &GlobResolver::default(), &extra)
                .unwrap();
        let untracked = &resolved.cache_config.unwrap().env_config.untracked_env;

        assert!(untracked.contains("PATH"));
        assert!(untracked.contains("USER_UNTRACKED"));
        assert!(untracked.contains("VP_HOME"));
        assert!(untracked.contains("EMBEDDER_*"));
        assert!(!untracked.contains("VP_*"));
    }
}
