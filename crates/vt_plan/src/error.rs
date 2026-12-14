#[expect(
    clippy::disallowed_types,
    reason = "Arc<Path> is used for non-UTF-8 path data in error types"
)]
use std::path::Path;
use std::{env::JoinPathsError, ffi::OsStr, sync::Arc};

use vt_graph::{display::TaskDisplay, query::TaskQueryError};
use vt_path::{AbsolutePath, relative::InvalidPathDataError};
use vt_str::Str;

use crate::{context::TaskRecursionError, envs::ResolveEnvError};

#[derive(Debug, thiserror::Error)]
pub enum CdCommandError {
    #[error("No home directory found for 'cd' command with no arguments")]
    NoHomeDirectory,

    #[error("Too many args for 'cd' command")]
    TooManyArgs,
}

#[derive(Debug, thiserror::Error)]
pub struct WhichError {
    pub program: Arc<OsStr>,
    pub path_env: Option<Arc<OsStr>>,
    pub cwd: Arc<AbsolutePath>,
    #[source]
    pub error: which::Error,
}
impl std::fmt::Display for WhichError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(
            f,
            "Failed to find executable {} under cwd {} with ",
            self.program.display(),
            self.cwd.as_path().display()
        )?;
        if let Some(path_env) = &self.path_env {
            write!(f, "PATH: {}", path_env.display())?;
        } else {
            write!(f, "No PATH")?;
        }
        Ok(())
    }
}

#[derive(Debug, thiserror::Error)]
pub enum PathFingerprintErrorKind {
    #[error(
        "Path {} is outside of the workspace {}",
        .path.as_path().display(),
        .workspace_path.as_path().display()
    )]
    PathOutsideWorkspace { path: Arc<AbsolutePath>, workspace_path: Arc<AbsolutePath> },
    #[error("Path {path:?} contains characters that make it non-portable")]
    NonPortableRelativePath {
        #[expect(clippy::disallowed_types, reason = "path may contain non-UTF-8 data")]
        path: Arc<Path>,
        #[source]
        error: InvalidPathDataError,
    },
}

#[derive(Debug)]
pub enum PathType {
    Cwd,
    Program,
    PackagePath,
}
impl std::fmt::Display for PathType {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Cwd => write!(f, "current working directory"),
            Self::Program => write!(f, "program path"),
            Self::PackagePath => write!(f, "package path"),
        }
    }
}

#[derive(Debug, thiserror::Error)]
#[error("Failed to fingerprint {path_type}")]
pub struct PathFingerprintError {
    pub path_type: PathType,
    #[source]
    pub kind: PathFingerprintErrorKind,
}

/// Errors that can occur when planning a specific execution from a task.
#[derive(Debug, thiserror::Error)]
pub enum Error {
    #[error("Tool entry path is not valid UTF-8: {path}")]
    NonUtf8ToolEntry { path: Arc<AbsolutePath> },

    #[error("Failed to plan tasks from `{command}` in task {task_display}")]
    NestPlan {
        task_display: TaskDisplay,
        command: Str,
        #[source]
        error: Box<Self>,
    },

    #[error(transparent)]
    PackageQueryResolve(#[from] vt_graph::query::PackageQueryResolveError),

    #[error("Failed to load task graph")]
    TaskGraphLoad(
        #[source]
        #[from]
        vt_graph::TaskGraphLoadError,
    ),

    #[error("Failed to execute 'cd' command")]
    CdCommand(
        #[source]
        #[from]
        CdCommandError,
    ),

    #[error(transparent)]
    ProgramNotFound(#[from] WhichError),

    #[error(transparent)]
    PathFingerprint(#[from] PathFingerprintError),

    #[error(transparent)]
    TaskRecursionDetected(#[from] TaskRecursionError),

    #[error(
        "Invalid vite task command: {program} with args {args:?} under cwd {}",
        .cwd.as_path().display()
    )]
    ParsePlanRequest {
        program: Str,
        args: Arc<[Str]>,
        cwd: Arc<AbsolutePath>,
        #[source]
        error: anyhow::Error,
    },

    #[error("Failed to add node_modules/.bin to PATH environment variable")]
    AddNodeModulesBinPath {
        #[source]
        join_paths_error: JoinPathsError,
    },

    #[error("Failed to resolve environment variables")]
    ResolveEnv(#[source] ResolveEnvError),

    #[error("Failed to resolve task configuration")]
    ResolveTaskConfig(
        #[source]
        #[from]
        vt_graph::config::ResolveTaskConfigError,
    ),

    #[error("No task specifier provided for 'run' command")]
    MissingTaskSpecifier,

    /// No tasks matched the query in a nested `vp run` call inside a task script.
    ///
    /// At the top level, an empty execution graph triggers the task selector UI.
    /// In a nested context there is no UI, so this is returned as an error instead.
    #[error("Task \"{0}\" not found")]
    NoTasksMatched(Str),

    /// One or more `--filter` expressions matched no packages and the user
    /// opted into strict mode with `--fail-if-no-match`. The message echoes
    /// the warning phrasing ("No packages matched the filter: ...") and joins
    /// multiple unmatched sources with `, ` so the chain renderer keeps it on
    /// a single line.
    #[error(
        "No packages matched the filter: {}",
        sources.iter().map(vt_str::Str::as_str).collect::<Vec<_>>().join(", ")
    )]
    NoPackagesMatched { sources: Vec<Str> },

    #[error("Invalid value for VP_RUN_CONCURRENCY_LIMIT: {0:?}")]
    InvalidConcurrencyLimitEnv(Arc<OsStr>),

    #[error("Invalid value for VP_RUN_BAIL: {0:?}, expected true or false")]
    InvalidBailEnv(Arc<OsStr>),

    #[error("Invalid value for VP_REMOTE_CACHE: {0:?}, expected off, read, or read-write")]
    InvalidRemoteCacheModeEnv(Arc<OsStr>),

    /// The value isn't shown, since it may contain credentials.
    #[error("Invalid value for VP_REMOTE_CACHE_URL: not valid UTF-8")]
    NonUtf8RemoteCacheUrlEnv,

    /// The value isn't shown, since it may contain credentials.
    #[error("Invalid value for VP_REMOTE_CACHE_URL")]
    InvalidRemoteCacheUrlEnv {
        #[source]
        error: vt_graph::config::remote_cache::InvalidEndpointUrlError,
    },

    #[error("Remote caching requires cache.remote.url or VP_REMOTE_CACHE_URL")]
    MissingRemoteCacheEndpoint,

    /// The value isn't shown, since it can be a credential.
    #[error("Invalid value for {0}: not valid UTF-8")]
    NonUtf8RemoteCacheAuthEnv(&'static str),

    #[error("Invalid remote cache header env var '{env_name}'")]
    InvalidRemoteCacheHeaderEnvName {
        env_name: Str,
        #[source]
        error: vt_graph::config::remote_cache::InvalidHeaderNameError,
    },

    #[error("Duplicate remote cache header '{header}': set by both '{first}' and '{second}'")]
    DuplicateRemoteCacheHeaderEnv {
        header: vt_graph::config::remote_cache::HeaderName,
        first: Str,
        second: Str,
    },

    /// The value isn't shown, since it can be a credential.
    #[error("Invalid value for {env_name} (remote cache header '{header}'): not valid UTF-8")]
    NonUtf8RemoteCacheHeaderEnv {
        header: vt_graph::config::remote_cache::HeaderName,
        env_name: Str,
    },

    /// The value isn't shown, since it can be a credential.
    #[error("Invalid value for {env_name} (remote cache header '{header}')")]
    InvalidRemoteCacheHeaderEnvValue {
        header: vt_graph::config::remote_cache::HeaderName,
        env_name: Str,
        #[source]
        error: vt_graph::config::remote_cache::InvalidHeaderValueError,
    },

    /// A cycle was detected in the task dependency graph during planning.
    ///
    /// This is caught by `AcyclicGraph::try_from_graph`, which validates that the
    /// graph is a DAG. The contained path lists all tasks forming the cycle
    /// as a closed loop (the first and last elements are the same).
    #[error("Cycle dependency detected: {}", _0.iter().map(std::string::ToString::to_string).collect::<Vec<_>>().join(" -> "))]
    CycleDependencyDetected(Vec<TaskDisplay>),
}

impl From<TaskQueryError> for Error {
    fn from(error: TaskQueryError) -> Self {
        match error {
            TaskQueryError::PackageQueryResolve(error) => Self::PackageQueryResolve(error),
            TaskQueryError::TaskGraphLoad(error) => Self::TaskGraphLoad(error),
        }
    }
}
