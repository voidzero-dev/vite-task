use std::sync::Arc;

use clap::Parser;
use vt_graph::{TaskSpecifier, query::TaskQuery};
use vt_path::AbsolutePath;
use vt_plan::plan_request::{CacheOverride, PlanOptions, QueryPlanRequest};
use vt_str::Str;
use vt_workspace::package_filter::{PackageQueryArgs, PackageQueryError};

/// Controls how task output is displayed.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, clap::ValueEnum)]
pub enum LogMode {
    /// Output streams directly to the terminal as tasks produce it.
    #[default]
    Interleaved,
    /// Each line is prefixed with `[packageName#taskName]`.
    Labeled,
    /// Output is buffered per task and printed as a block after each task completes.
    Grouped,
}

/// Remote cache mode selected with `--remote-cache`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, clap::ValueEnum)]
pub enum RemoteCacheMode {
    /// Remote caching is disabled.
    Off,
    /// Cached results are downloaded.
    Read,
    /// Cached results are downloaded and new results are uploaded after successful execution.
    ReadWrite,
}

impl From<RemoteCacheMode> for vt_plan::remote_cache::RemoteCacheMode {
    fn from(mode: RemoteCacheMode) -> Self {
        match mode {
            RemoteCacheMode::Off => Self::Off,
            RemoteCacheMode::Read => Self::Read,
            RemoteCacheMode::ReadWrite => Self::ReadWrite,
        }
    }
}

#[derive(Debug, Clone, clap::Subcommand)]
pub enum CacheSubcommand {
    /// Clean up all the cache
    Clean,
}

/// Flags that control how a `run` command selects tasks.
#[derive(Debug, Clone, PartialEq, Eq, clap::Args)]
#[expect(clippy::struct_excessive_bools, reason = "CLI flags are naturally boolean")]
pub struct RunFlags {
    #[clap(flatten)]
    pub package_query: PackageQueryArgs,

    /// Do not run dependencies specified in `dependsOn` fields.
    #[clap(default_value = "false", long)]
    pub ignore_depends_on: bool,

    /// Exit successfully without running anything when no selected package
    /// has the task, instead of failing with "Task not found".
    #[clap(default_value = "false", long)]
    pub if_present: bool,

    /// Keep running other tasks after a task fails.
    ///
    /// Tasks that depend on a failed task don't run, and the run still exits
    /// with a non-zero code. Without this flag or `--bail`, `VP_RUN_BAIL`
    /// decides, then `bail` in the workspace root config, and runs bail by
    /// default.
    // Named as in pnpm, which has the same behavior.
    #[clap(long, overrides_with_all = ["bail", "no_bail"])]
    pub no_bail: bool,

    /// Stop the run after the first task fails. This is the default; use it to
    /// override `VP_RUN_BAIL=false`, `bail: false` in the config, or an
    /// earlier `--no-bail`.
    #[clap(long, overrides_with_all = ["bail", "no_bail"])]
    pub bail: bool,

    /// Show full detailed summary after execution. A cache miss checks every
    /// input, so the summary lists every change. Twice (`-vv`), it also lists
    /// everything each cached run depends on, and its outputs.
    #[clap(short = 'v', long, action = clap::ArgAction::Count)]
    pub verbose: u8,

    /// Force caching on for all tasks and scripts.
    #[clap(long, conflicts_with = "no_cache")]
    pub cache: bool,

    /// Force caching off for all tasks and scripts.
    #[clap(long, conflicts_with = "cache")]
    pub no_cache: bool,

    /// How the remote cache is accessed (`VP_REMOTE_CACHE`).
    ///
    /// Overrides `VP_REMOTE_CACHE`. When neither is set, defaults to `read` when
    /// an endpoint is configured (`cache.remote.url` or `VP_REMOTE_CACHE_URL`),
    /// or `off` otherwise.
    ///
    /// Custom request headers can be configured via `cache.remote.headers` or
    /// `VP_REMOTE_CACHE_HEADER_<NAME>` environment variables (`_` maps to `-`).
    #[clap(long)]
    pub remote_cache: Option<RemoteCacheMode>,

    /// Maximum number of tasks to run concurrently. Defaults to 4.
    #[clap(long)]
    pub concurrency_limit: Option<usize>,

    /// Run tasks without dependency ordering. Sets concurrency to unlimited
    /// unless `--concurrency-limit` is also specified.
    #[clap(long, default_value = "false")]
    pub parallel: bool,
}

impl RunFlags {
    /// `Some(true)` for `--bail`, `Some(false)` for `--no-bail`, and `None`
    /// for neither. Of the two, the last one passed wins.
    #[must_use]
    pub const fn bail(&self) -> Option<bool> {
        if self.bail {
            Some(true)
        } else if self.no_bail {
            Some(false)
        } else {
            None
        }
    }

    #[must_use]
    pub const fn cache_override(&self) -> CacheOverride {
        if self.cache {
            CacheOverride::ForceEnabled
        } else if self.no_cache {
            CacheOverride::ForceDisabled
        } else {
            CacheOverride::None
        }
    }
}

// ━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━
// Public CLI types (clap-parsed)
// ━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━

/// Arguments for the `run` subcommand as parsed by clap.
///
/// Contains the `--last-details` flag which is resolved into a separate
/// `ResolvedCommand::RunLastDetails` variant internally.
///
/// `trailing_var_arg` at the command level makes clap stop matching flags once
/// the trailing positional starts being filled. This means all tokens after the
/// task name are passed through to the task verbatim, preventing flags like `-v`
/// from being intercepted. Flags intended for `vp` itself (e.g. `--verbose`,
/// `-r`) must appear **before** the task name.
///
/// See <https://github.com/voidzero-dev/vite-task/issues/285>.
#[derive(Debug, clap::Parser)]
#[command(
    trailing_var_arg = true,
    after_long_help = "Environment Variables:\n  VP_REMOTE_CACHE                Remote cache mode: off, read, or read-write\n  VP_REMOTE_CACHE_URL            Remote cache endpoint URL (overrides cache.remote.url)\n  VP_REMOTE_CACHE_HEADER_<NAME>  Extra HTTP header for remote cache requests (_ maps to -)\n  VP_RUN_BAIL                    Whether a failed task stops the run: true or false"
)]
pub struct RunCommand {
    #[clap(flatten)]
    pub(crate) flags: RunFlags,

    /// How task output is displayed.
    #[clap(long, default_value = "interleaved")]
    pub(crate) log: LogMode,

    /// Show what the run would do, and whether each command would hit the
    /// cache, without running anything or writing to the cache.
    #[clap(long)]
    pub(crate) dry_run: bool,

    /// Display the detailed summary of the last run.
    #[clap(long, exclusive = true)]
    pub(crate) last_details: bool,

    /// Rejected with a pointer to `--no-bail`. Turborepo users and agents may
    /// try `--continue`, but `vp run` names it as pnpm does, and unlike
    /// Turborepo's bare `--continue`, the dependents of a failed task don't run.
    #[clap(
        long = "continue",
        hide = true,
        num_args = 0..=1,
        require_equals = true,
        default_missing_value = "",
        overrides_with = "continue_"
    )]
    pub(crate) continue_: Option<Str>,

    /// Print JSON instead of text. Without a task, print every package and task
    /// in the workspace, and run nothing. With a task, print what the run would
    /// do, which requires `--dry-run`.
    #[clap(long, conflicts_with = "log")]
    pub(crate) json: bool,

    #[clap(
        allow_hyphen_values = true,
        value_names = ["TASK_SPECIFIER", "ADDITIONAL_ARGS"],
        long_help = "Task to run, as `packageName#taskName` or just `taskName`.\nAny arguments after the task name are forwarded to the task process.\nRunning `vp run` without a task name shows an interactive task selector."
    )]
    pub(crate) task_and_args: Vec<Str>,
}

/// vite task CLI subcommands as parsed by clap.
///
/// vite task CLI subcommands as parsed by clap.
///
/// Pass directly to `Session::main` or `HandledCommand::ViteTaskCommand`.
/// The `--last-details` flag on the `run` subcommand is resolved internally.
#[derive(Debug, Parser)]
pub enum Command {
    /// Run tasks
    Run(RunCommand),
    /// Manage the task cache
    Cache {
        #[clap(subcommand)]
        subcmd: CacheSubcommand,
    },
}

impl Command {
    /// Resolve the clap-parsed command into the dispatched [`ResolvedCommand`] enum.
    ///
    /// When `--last-details` is set on the `run` subcommand, this produces
    /// [`ResolvedCommand::RunLastDetails`] instead of [`ResolvedCommand::Run`],
    /// making the exclusivity enforced at the type level.
    ///
    /// # Errors
    ///
    /// Returns the clap error of [`RunCommand::resolve`].
    pub(crate) fn into_resolved(self, program_name: &str) -> Result<ResolvedCommand, clap::Error> {
        match self {
            Self::Run(run) => run.resolve(program_name),
            Self::Cache { subcmd } => Ok(ResolvedCommand::Cache { subcmd }),
        }
    }
}

// ━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━
// Internal resolved types (used for dispatch — `--last-details` is a separate variant)
// ━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━

/// Resolved CLI command for internal dispatch.
///
/// Unlike [`Command`], this enum makes `--last-details` a separate variant
/// ([`ResolvedCommand::RunLastDetails`]) so that it is exclusive at the type level —
/// there is no way to combine it with task execution fields.
#[derive(Debug)]
pub enum ResolvedCommand {
    /// Run tasks with the given parameters.
    Run(ResolvedRunCommand),
    /// Display the saved detailed summary of the last run (`--last-details`).
    RunLastDetails,
    /// Print the task graph as JSON (`--json` without a task).
    TaskGraphJson,
    /// Manage the task cache.
    Cache { subcmd: CacheSubcommand },
}

/// Resolved arguments for executing tasks.
///
/// Does not contain `last_details` — that case is represented by
/// [`ResolvedCommand::RunLastDetails`] instead.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ResolvedRunCommand {
    /// `packageName#taskName` or `taskName`. If omitted, lists all available tasks.
    pub task_specifier: Option<Str>,

    pub flags: RunFlags,

    /// Additional arguments to pass to the tasks.
    pub additional_args: Vec<Str>,

    /// Whether the tasks run, and how their output is shown.
    pub mode: RunMode,
}

/// Whether a run runs its tasks. A dry run has no task output, so `--log`
/// has nothing to shape there.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RunMode {
    /// Run the tasks, showing their output as `log` says.
    Real { log: LogMode },
    /// `--dry-run`: show what the run would do, without running anything.
    Dry,
    /// `--dry-run --json`: print the run plan as JSON, without running
    /// anything.
    DryJson,
}

impl ResolvedRunCommand {
    /// What bare `vp run`, with no argument, resolves to.
    ///
    /// # Panics
    ///
    /// Panics if parsing a hardcoded bare `RunCommand` fails (should never happen).
    pub(crate) fn bare() -> Self {
        let bare = RunCommand::try_parse_from::<_, &str>([])
            .expect("parsing hardcoded bare command should never fail");
        let mode = RunMode::Real { log: bare.log };
        bare.into_run(mode)
    }
}

impl RunCommand {
    /// Whether `--json` is the only argument, asking for the task graph as JSON.
    ///
    /// # Panics
    ///
    /// Panics if parsing a hardcoded bare `RunCommand` fails (should never happen).
    #[must_use]
    pub fn is_task_graph_json(&self) -> bool {
        let bare = Self::try_parse_from::<_, &str>([])
            .expect("parsing hardcoded bare command should never fail");
        self.json
            && !self.dry_run
            && self.continue_.is_none()
            && self.task_and_args.is_empty()
            && self.flags == bare.flags
    }

    /// Resolve the parsed arguments into what the command line asks for,
    /// checking the combinations that clap can't: `--json` alone asks for the
    /// task graph, which takes no other argument, and `--json` with a task
    /// requires `--dry-run`, which asks for the run plan. `--dry-run --json`
    /// without a task fails when it's planned, as `--dry-run` does.
    /// `program_name`, such as `vp`, names the command in an error's usage
    /// line.
    ///
    /// # Errors
    ///
    /// Returns a clap error, formatted like the ones clap reports while parsing.
    pub(crate) fn resolve(self, program_name: &str) -> Result<ResolvedCommand, clap::Error> {
        use clap::error::ErrorKind;

        if self.continue_.is_some() {
            return Err(run_usage_error(
                program_name,
                ErrorKind::UnknownArgument,
                "unexpected argument '--continue' found\n\n  tip: use '--no-bail' to keep running other tasks after a task fails (tasks that depend on a failed task still don't run)",
            ));
        }
        if self.last_details {
            return Ok(ResolvedCommand::RunLastDetails);
        }
        if self.is_task_graph_json() {
            return Ok(ResolvedCommand::TaskGraphJson);
        }
        let mode = match (self.json, self.dry_run) {
            (false, false) => RunMode::Real { log: self.log },
            (false, true) => RunMode::Dry,
            (true, true) => RunMode::DryJson,
            (true, false) => {
                let (kind, message) = if self.task_and_args.is_empty() {
                    (
                        ErrorKind::ArgumentConflict,
                        "the argument '--json' cannot be used with one or more of the other specified arguments",
                    )
                } else {
                    (
                        ErrorKind::MissingRequiredArgument,
                        "with a task, '--json' is only supported with '--dry-run' for now",
                    )
                };
                return Err(run_usage_error(program_name, kind, message));
            }
        };
        Ok(ResolvedCommand::Run(self.into_run(mode)))
    }

    /// The run command with `mode`, its task specifier split from the args
    /// after it.
    fn into_run(self, mode: RunMode) -> ResolvedRunCommand {
        let mut iter = self.task_and_args.into_iter();
        let task_specifier = iter.next();
        let additional_args: Vec<Str> = iter.collect();
        ResolvedRunCommand { task_specifier, flags: self.flags, additional_args, mode }
    }
}

/// A clap error with `message`, whose usage line is that of `program_name run`.
fn run_usage_error(
    program_name: &str,
    kind: clap::error::ErrorKind,
    message: &'static str,
) -> clap::Error {
    use clap::CommandFactory as _;

    let mut command = Command::command().bin_name(program_name);
    command.build();
    command.find_subcommand_mut("run").expect("`run` is a subcommand").error(kind, message)
}

#[derive(thiserror::Error, Debug)]
pub enum CLITaskQueryError {
    #[error("no task specifier provided")]
    MissingTaskSpecifier,

    #[error(transparent)]
    PackageQuery(#[from] PackageQueryError),
}

impl ResolvedRunCommand {
    /// Convert to `QueryPlanRequest`, or return an error if invalid.
    ///
    /// # Errors
    ///
    /// Returns an error if conflicting flags are set or if a `--filter` expression
    /// cannot be parsed.
    pub fn into_query_plan_request(
        self,
        cwd: &Arc<AbsolutePath>,
    ) -> Result<(QueryPlanRequest, bool), CLITaskQueryError> {
        let raw_specifier = self.task_specifier.ok_or(CLITaskQueryError::MissingTaskSpecifier)?;
        let task_specifier = TaskSpecifier::parse_raw(&raw_specifier);

        let cache_override = self.flags.cache_override();
        let include_explicit_deps = !self.flags.ignore_depends_on;
        let concurrency_limit = self.flags.concurrency_limit.map(|n| n.max(1));
        let parallel = self.flags.parallel;
        let if_present = self.flags.if_present;
        let bail = self.flags.bail();
        // Read before `into_package_query` consumes the args.
        let fail_if_no_match = self.flags.package_query.fail_if_no_match;

        let (package_query, is_cwd_only) =
            self.flags.package_query.into_package_query(task_specifier.package_name, cwd)?;

        Ok((
            QueryPlanRequest {
                query: TaskQuery {
                    package_query,
                    task_name: task_specifier.task_name,
                    include_explicit_deps,
                },
                plan_options: PlanOptions {
                    extra_args: self.additional_args.into(),
                    cache_override,
                    remote_cache_mode: self.flags.remote_cache.map(Into::into),
                    concurrency_limit,
                    parallel,
                    bail,
                    fail_if_no_match,
                    if_present,
                },
            },
            is_cwd_only,
        ))
    }
}

#[cfg(test)]
mod tests {
    use clap::CommandFactory as _;

    use super::RunCommand;

    #[test]
    fn run_help_documents_remote_cache_flag_and_env_vars() {
        let help = RunCommand::command().render_long_help().to_string();
        assert!(help.contains("--remote-cache"), "{help}");
        assert!(help.contains("VP_REMOTE_CACHE"), "{help}");
        assert!(help.contains("VP_REMOTE_CACHE_URL"), "{help}");
        assert!(help.contains("VP_REMOTE_CACHE_HEADER_<NAME>"), "{help}");
    }

    #[test]
    fn run_help_documents_bail_flags_and_hides_continue() {
        let help = RunCommand::command().render_long_help().to_string();
        assert!(help.contains("--no-bail"), "{help}");
        assert!(help.contains("--bail"), "{help}");
        assert!(help.contains("VP_RUN_BAIL"), "{help}");
        assert!(!help.contains("--continue"), "{help}");
    }

    #[test]
    fn repeated_bail_flags_are_accepted() {
        use clap::Parser as _;

        for (args, expected) in [
            (&["--no-bail", "--no-bail"][..], Some(false)),
            (&["--bail", "--bail"][..], Some(true)),
            (&["--bail", "--no-bail", "--no-bail"][..], Some(false)),
        ] {
            let command =
                RunCommand::try_parse_from(std::iter::once("run").chain(args.iter().copied()))
                    .unwrap_or_else(|err| panic!("{args:?}: {err}"));
            assert_eq!(command.flags.bail(), expected, "{args:?}");
        }
    }
}
