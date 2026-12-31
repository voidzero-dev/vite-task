mod cache;
mod event;
mod execute;
mod json;
pub(crate) mod reporter;
mod task_graph_json;

// Re-export types that are part of the public API
use std::{ffi::OsStr, fmt::Debug, io::IsTerminal, rc::Rc, sync::Arc};

use anyhow::Context as _;
pub use cache::{CacheMiss, Change, Comparison};
use cache::{ExecutionCache, FileCheck, REMOTE_CACHE_NO_BACKOFF_ENV};
use event::RunKind;
use once_cell::sync::OnceCell;
pub use reporter::ExitStatus;
use reporter::{
    ColorSupport, GroupedReporterBuilder, InterleavedReporterBuilder, JsonReporterBuilder,
    LabeledReporterBuilder, RUN_PLAN_SCHEMA, SummaryReporterBuilder,
    summary::{LastRunSummary, ReadSummaryError, format_full_summary},
};
use rustc_hash::FxHashMap;
use vt_casefold::EnvName;
use vt_graph::{
    IndexedTaskGraph, TaskGraphLoadError,
    config::{GlobResolver, user::UserCacheConfig},
    loader::UserConfigLoader,
    query::TaskQuery,
};
use vt_path::{AbsolutePath, AbsolutePathBuf};
use vt_plan::{
    ExecutionGraph, ExecutionItemKind,
    plan_request::{
        PlanOptions, PlanRequest, QueryPlanRequest, ScriptCommand, SyntheticPlanRequest,
    },
    prepend_path_env,
};
use vt_remote_cache::TlsConfig;
use vt_select::SelectItem;
use vt_str::Str;
use vt_workspace::{WorkspaceRoot, find_workspace_root, package_graph::PackageQuery};

use crate::cli::{
    CacheSubcommand, Command, ResolvedCommand, ResolvedRunCommand, RunCommand, RunMode,
};

/// Why [`Session::plan_from_cli_run`] couldn't plan a command.
#[derive(Debug, thiserror::Error)]
pub enum PlanFromCliError {
    /// The arguments can't be combined, reported as `vp run` reports it.
    #[error(transparent)]
    Cli(#[from] clap::Error),
    /// The command doesn't run tasks, such as `--last-details`.
    #[error("not a command that runs tasks")]
    NotARun,
    #[error(transparent)]
    Plan(#[from] vt_plan::Error),
}

/// Error type for [`Session::main`].
///
/// `EarlyExit` represents a non-error exit (e.g. printing a task list) and
/// the caller should exit with the contained status without printing an error.
/// It exists only for easier `?` control flow.
enum SessionError {
    Anyhow(anyhow::Error),
    EarlyExit(ExitStatus),
}

impl<T> From<T> for SessionError
where
    anyhow::Error: From<T>,
{
    fn from(err: T) -> Self {
        Self::Anyhow(anyhow::Error::from(err))
    }
}

/// Builds the task graph the first time it's needed.
///
/// Building it reads every `package.json` and the root `vite.config.*`, which
/// commands such as `vp cache clean` don't need.
#[derive(Debug)]
struct TaskGraphCell<'a> {
    workspace_root: WorkspaceRoot,
    config_loader: &'a dyn UserConfigLoader,
    glob_resolver: Rc<GlobResolver>,
    extra_untracked_env: Arc<[Str]>,
    graph: tokio::sync::OnceCell<IndexedTaskGraph<'a>>,
}

impl<'a> TaskGraphCell<'a> {
    async fn get(&self) -> Result<&IndexedTaskGraph<'a>, TaskGraphLoadError> {
        self.graph
            .get_or_try_init(|| {
                IndexedTaskGraph::load(
                    &self.workspace_root,
                    self.config_loader,
                    Rc::clone(&self.glob_resolver),
                    Arc::clone(&self.extra_untracked_env),
                )
            })
            .await
    }
}

pub struct SessionConfig<'a> {
    pub command_handler: &'a mut (dyn CommandHandler + 'a),
    pub user_config_loader: &'a mut (dyn UserConfigLoader + 'a),
    pub program_name: Str,
    /// Additional environment variable patterns passed through to cached tasks
    /// without fingerprinting, on top of the built-in defaults.
    pub extra_untracked_env: Vec<Str>,
    /// Returns how remote cache requests verify certificates. Called once,
    /// when the first remote cache client is created, so commands without a
    /// remote cache never call it.
    pub remote_cache_tls: Arc<dyn Fn() -> TlsConfig + Send + Sync>,
}

/// The result of a [`CommandHandler::handle_command`] call.
#[derive(Debug)]
pub enum HandledCommand {
    /// The command was synthesized into a task (e.g., `vp lint` → `oxlint`).
    Synthesized(SyntheticPlanRequest),
    /// The command is a vite task CLI command (e.g., `vp run build`).
    ViteTaskCommand(Command),
    /// The command should be executed verbatim as an external process.
    Verbatim,
}

/// Handles commands found in task scripts to determine how they should be executed.
///
/// The implementation should return:
/// - [`HandledCommand::Synthesized`] to replace the command with a synthetic task.
/// - [`HandledCommand::ViteTaskCommand`] when the command is a vite task CLI invocation.
/// - [`HandledCommand::Verbatim`] to execute the command as-is as an external process.
#[async_trait::async_trait(?Send)]
pub trait CommandHandler: Debug {
    /// Called for every command in task scripts to determine how it should be handled.
    async fn handle_command(
        &mut self,
        command: &mut ScriptCommand,
    ) -> anyhow::Result<HandledCommand>;
}

#[derive(derive_more::Debug)]
struct PlanRequestParser<'a> {
    command_handler: &'a mut (dyn CommandHandler + 'a),
}

#[async_trait::async_trait(?Send)]
impl vt_plan::PlanRequestParser for PlanRequestParser<'_> {
    async fn get_plan_request(
        &mut self,
        command: &mut ScriptCommand,
    ) -> anyhow::Result<Option<PlanRequest>> {
        match self.command_handler.handle_command(command).await? {
            HandledCommand::Synthesized(synthetic) => Ok(Some(PlanRequest::Synthetic(synthetic))),
            HandledCommand::ViteTaskCommand(cli_command) => {
                match cli_command.into_resolved(&command.program)? {
                    ResolvedCommand::Cache { .. }
                    | ResolvedCommand::RunLastDetails
                    | ResolvedCommand::TaskGraphJson => Ok(Some(PlanRequest::Synthetic(
                        command.to_synthetic_plan_request(UserCacheConfig::disabled()),
                    ))),
                    // A nested dry run isn't inlined. It runs as a process, which
                    // prints its own dry run, so an enclosing dry run doesn't run it.
                    ResolvedCommand::Run(run_command)
                        if matches!(run_command.mode, RunMode::Dry | RunMode::DryJson) =>
                    {
                        Ok(Some(PlanRequest::Synthetic(
                            command.to_synthetic_plan_request(UserCacheConfig::disabled()),
                        )))
                    }
                    ResolvedCommand::Run(run_command) => {
                        match run_command.into_query_plan_request(&command.cwd) {
                            Ok((query_plan_request, _)) => {
                                Ok(Some(PlanRequest::Query(query_plan_request)))
                            }
                            Err(crate::cli::CLITaskQueryError::MissingTaskSpecifier) => {
                                Ok(Some(PlanRequest::Synthetic(
                                    command.to_synthetic_plan_request(UserCacheConfig::disabled()),
                                )))
                            }
                            Err(err) => Err(err.into()),
                        }
                    }
                }
            }
            HandledCommand::Verbatim => Ok(None),
        }
    }
}

/// Represents a vite task session for planning and executing tasks. A process typically has one session.
///
/// A session manages task graph loading internally and provides non-consuming methods to plan and/or execute tasks (allows multiple plans/executions per session).
pub struct Session<'a> {
    workspace_path: Arc<AbsolutePath>,
    /// A session doesn't necessarily load the task graph immediately.
    /// The task graph is loaded on-demand and cached for future use.
    task_graph: TaskGraphCell<'a>,

    /// Shared by task graph loading and every plan, so each cache glob pattern is parsed once.
    glob_resolver: Rc<GlobResolver>,

    /// Session-level untracked env patterns added on top of built-in defaults.
    extra_untracked_env: Arc<[Str]>,

    envs: Arc<FxHashMap<EnvName<Arc<OsStr>>, Arc<OsStr>>>,
    cwd: Arc<AbsolutePath>,

    plan_request_parser: PlanRequestParser<'a>,

    program_name: Str,

    remote_cache_tls: Arc<dyn Fn() -> TlsConfig + Send + Sync>,

    /// Loaded on first access, so commands that run no graph don't create the cache
    /// folder. The database in it is opened later, by the first task that uses it.
    cache: OnceCell<ExecutionCache>,
    /// Per-schema-version cache directory (e.g. `node_modules/.vite/task-cache/v13`)
    /// that holds the database and output archives for this build.
    cache_path: AbsolutePathBuf,
    /// Root task-cache directory (parent of all `vN` version directories).
    /// Used by `cache clean` to remove every version's cache (and any leftover
    /// from a pre-versioned layout) in one shot.
    cache_root: AbsolutePathBuf,
}

fn get_cache_path_of_workspace(workspace_root: &AbsolutePath) -> AbsolutePathBuf {
    std::env::var("VITE_CACHE_PATH").map_or_else(
        |_| workspace_root.join("node_modules/.vite/task-cache"),
        |env_cache_path| {
            AbsolutePathBuf::new(env_cache_path.into()).expect("Cache path should be absolute")
        },
    )
}

impl<'a> Session<'a> {
    /// Initialize a session with real environment variables and cwd
    ///
    /// # Errors
    ///
    /// Returns an error if the current directory cannot be determined or
    /// if workspace initialization fails.
    #[tracing::instrument(level = "debug", skip_all)]
    pub fn init(config: SessionConfig<'a>) -> anyhow::Result<Self> {
        #[expect(
            clippy::disallowed_methods,
            reason = "Session::init is the only place that bootstraps the session env snapshot"
        )]
        let envs = std::env::vars_os()
            .map(|(k, v)| {
                (EnvName::new(Arc::<OsStr>::from(k.as_os_str())), Arc::<OsStr>::from(v.as_os_str()))
            })
            .collect();
        Self::init_with(envs, vt_path::current_dir()?.into(), config)
    }

    /// The workspace's task graph, loaded on first access.
    ///
    /// # Errors
    ///
    /// Returns an error if the task graph cannot be loaded from the workspace configuration.
    #[tracing::instrument(level = "debug", skip_all)]
    pub async fn task_graph(&self) -> Result<&IndexedTaskGraph<'a>, TaskGraphLoadError> {
        self.task_graph.get().await
    }

    /// Initialize a session with custom cwd, environment variables. Useful for testing.
    ///
    /// # Errors
    ///
    /// Returns an error if workspace root cannot be found or PATH env cannot be prepended.
    #[tracing::instrument(level = "debug", skip_all)]
    pub fn init_with(
        mut envs: FxHashMap<EnvName<Arc<OsStr>>, Arc<OsStr>>,
        cwd: Arc<AbsolutePath>,
        config: SessionConfig<'a>,
    ) -> anyhow::Result<Self> {
        let (workspace_root, _) = find_workspace_root(&cwd)?;
        let cache_root = get_cache_path_of_workspace(&workspace_root.path);
        // Nest the cache in a per-schema-version subdirectory so builds that pin
        // different schema versions don't share (and corrupt) one database.
        let cache_path = cache_root.join(cache::cache_schema_dir_name().as_str());

        // Prepend workspace's node_modules/.bin to PATH
        let workspace_node_modules_bin = workspace_root.path.join("node_modules").join(".bin");
        prepend_path_env(&mut envs, &workspace_node_modules_bin)?;

        let glob_resolver = Rc::new(GlobResolver::default());
        let extra_untracked_env: Arc<[Str]> = config.extra_untracked_env.into();

        Ok(Self {
            workspace_path: Arc::clone(&workspace_root.path),
            task_graph: TaskGraphCell {
                workspace_root,
                config_loader: config.user_config_loader,
                glob_resolver: Rc::clone(&glob_resolver),
                extra_untracked_env: Arc::clone(&extra_untracked_env),
                graph: tokio::sync::OnceCell::new(),
            },
            glob_resolver,
            extra_untracked_env,
            envs: Arc::new(envs),
            cwd,
            plan_request_parser: PlanRequestParser { command_handler: config.command_handler },
            program_name: config.program_name,
            remote_cache_tls: config.remote_cache_tls,
            cache: OnceCell::new(),
            cache_path,
            cache_root,
        })
    }

    /// Primary entry point for CLI usage. Plans and executes the given command.
    ///
    /// Any error encountered during planning or execution is printed to stderr
    /// with a bold red `error:` prefix, with each level of the error chain on
    /// its own `* `-prefixed line. Returns the exit status — callers exit the
    /// process with it.
    #[tracing::instrument(level = "debug", skip_all)]
    pub async fn main(mut self, command: Command) -> ExitStatus {
        match self.main_inner(command).await {
            Ok(()) => ExitStatus::SUCCESS,
            Err(SessionError::EarlyExit(status)) => status,
            Err(SessionError::Anyhow(err)) => {
                print_error(&err);
                ExitStatus::FAILURE
            }
        }
    }

    /// # Panics
    ///
    /// Panics if parsing a hardcoded bare `RunCommand` fails (should never happen).
    async fn main_inner(&mut self, command: Command) -> Result<(), SessionError> {
        let command = match command.into_resolved(&self.program_name) {
            Ok(command) => command,
            Err(err) => {
                // Printed as clap prints the errors it finds while parsing.
                let _ = err.print();
                return Err(SessionError::EarlyExit(ExitStatus(
                    u8::try_from(err.exit_code()).unwrap_or(2),
                )));
            }
        };
        match command {
            ResolvedCommand::Cache { ref subcmd } => self.handle_cache_command(subcmd),
            ResolvedCommand::RunLastDetails => self.show_last_run_details(),
            ResolvedCommand::TaskGraphJson => self.print_task_graph_json().await,
            ResolvedCommand::Run(run_command) => {
                let Some(graph) = self.plan_run(&run_command).await? else {
                    return Ok(());
                };

                let run_kind = match run_command.mode {
                    RunMode::Real { .. } => RunKind::Real,
                    RunMode::Dry | RunMode::DryJson => RunKind::Dry,
                };
                let builder = match run_command.mode {
                    RunMode::Real { log } => {
                        self.text_reporter(&run_command, &graph, log, run_kind)
                    }
                    // A dry run's lines are the interleaved reporter's.
                    RunMode::Dry => self.text_reporter(
                        &run_command,
                        &graph,
                        crate::cli::LogMode::Interleaved,
                        run_kind,
                    ),
                    RunMode::DryJson => {
                        let stdout = std::io::stdout();
                        let pretty = stdout.is_terminal();
                        self.run_plan_reporter(&graph, Box::new(stdout), pretty)?
                    }
                };
                // Don't let SIGINT/CTRL_C kill the runner. Child tasks receive
                // the signal directly from the terminal driver and handle it
                // themselves. Ctrl-C cancels the interrupt token, and nothing
                // else does. That stops the run without killing running
                // processes (see `CancelScope`): no new tasks or cache
                // lookups start, and in-flight results aren't cached. It also
                // cancels remote cache uploads.
                //
                // On Windows, an ancestor process (e.g. cargo) may have been
                // created with CREATE_NEW_PROCESS_GROUP, which sets a per-process
                // flag that silently drops CTRL_C_EVENT before it reaches
                // registered handlers. Clear it so our handler fires.
                //
                // SAFETY: Passing (None, FALSE) clears the inherited
                // CTRL_C ignore flag.
                #[cfg(windows)]
                unsafe {
                    unsafe extern "system" {
                        fn SetConsoleCtrlHandler(
                            handler: Option<unsafe extern "system" fn(u32) -> i32>,
                            add: i32,
                        ) -> i32;
                    }
                    SetConsoleCtrlHandler(None, 0);
                }
                let interrupt_token = tokio_util::sync::CancellationToken::new();
                let it = interrupt_token.clone();
                ctrlc::set_handler(move || it.cancel())?;

                // `-v` lists every change, so the file check checks every file.
                let file_check = FileCheck::from_verbosity(run_command.flags.verbose);
                self.execute_graph(graph, builder, run_kind, file_check, interrupt_token)
                    .await
                    .map_err(SessionError::EarlyExit)
            }
        }
    }

    fn handle_cache_command(&self, subcmd: &CacheSubcommand) -> Result<(), SessionError> {
        match subcmd {
            CacheSubcommand::Clean => {
                // Remove the whole task-cache directory (every version), not just
                // the current build's `vN` subdirectory.
                if self.cache_root.as_path().exists() {
                    std::fs::remove_dir_all(&self.cache_root)?;
                }
            }
        }
        Ok(())
    }

    /// The graph that `run_command` runs, or `None` when `--filter` selects no
    /// package, which the planner has already warned about, or when
    /// `--if-present` finds no package with the task. A run plan
    /// (`--json`) of no tasks is still a document, so it gets the empty graph.
    async fn plan_run(
        &mut self,
        run_command: &ResolvedRunCommand,
    ) -> Result<Option<ExecutionGraph>, SessionError> {
        let is_interactive = std::io::stdin().is_terminal() && std::io::stdout().is_terminal();

        let Some(task_specifier) = &run_command.task_specifier else {
            // No task specifier (e.g. `vp run` or `vp run --verbose`).
            // Only bare `vp run` enters the selector; with extra flags, error.
            let bare = ResolvedRunCommand::bare();

            // Normalize the run_command for comparison by ignoring cache flags, which don't affect task selection.
            let mut normalized_run_command = run_command.clone();
            normalized_run_command.flags.cache = false;

            if normalized_run_command != bare {
                return Err(vt_plan::Error::MissingTaskSpecifier.into());
            }
            let qpr = self.handle_no_task(is_interactive, run_command).await?;
            return Ok(Some(self.plan_from_query(qpr).await?));
        };

        let cwd = Arc::clone(&self.cwd);
        let (plan_result, is_cwd_only) =
            self.plan_from_cli_run_resolved(cwd, run_command.clone()).await?;
        if plan_result.graph.graph.node_count() > 0 {
            return Ok(Some(plan_result.graph));
        }
        // Four empty-graph outcomes, in order of precedence:
        //   1. `--filter` selected zero packages — the planner has
        //      already warned per filter; exit 0 silently. This is the
        //      pnpm-compatible default; `--fail-if-no-match` opts in
        //      to strict behaviour and is raised inside the planner.
        //   2. `--if-present` — no selected package has the task; exit 0
        //      silently, as pnpm does.
        //   3. Bare `vp run` (cwd-only, no execution flags) — fall
        //      through to the interactive task selector.
        //   4. Otherwise (e.g. typoed task, `-r` with no matching
        //      package) — surface NoTasksMatched.
        let has_execution_flags =
            run_command.flags.concurrency_limit.is_some() || run_command.flags.parallel;
        if plan_result.no_packages_matched || run_command.flags.if_present {
            Ok((run_command.mode == RunMode::DryJson).then_some(plan_result.graph))
        } else if is_cwd_only && !has_execution_flags && run_command.mode != RunMode::DryJson {
            let qpr = self.handle_no_task(is_interactive, run_command).await?;
            Ok(Some(self.plan_from_query(qpr).await?))
        } else {
            Err(vt_plan::Error::NoTasksMatched(task_specifier.clone()).into())
        }
    }

    /// Show the task selector or list, and return a plan request for the selected task.
    ///
    /// In interactive mode, shows a fuzzy-searchable selection list. On selection,
    /// returns `Ok(QueryPlanRequest)` using the selected entry's filesystem path
    /// (not its display name) for package matching.
    ///
    /// In non-interactive mode, prints the task list (or "did you mean" suggestions)
    /// and returns `Err(SessionError::EarlyExit(_))` — no further execution needed.
    #[expect(
        clippy::too_many_lines,
        reason = "builds interactive/non-interactive select items and handles selection"
    )]
    async fn handle_no_task(
        &self,
        is_interactive: bool,
        run_command: &ResolvedRunCommand,
    ) -> Result<QueryPlanRequest, SessionError> {
        let not_found_name = run_command.task_specifier.as_deref();
        let cwd = Arc::clone(&self.cwd);
        let task_graph = self.task_graph().await?;
        let current_package_path = task_graph.get_package_path_from_cwd(&cwd).cloned();
        // Listing loads every package's config, including ones the run never
        // reached. When one fails to load, a run that named a task reports the
        // task as not found, as it would without the fallback, instead of an
        // unrelated package's error.
        let mut entries = match task_graph.list_tasks().await {
            Ok(entries) => entries,
            Err(error) => {
                return Err(run_command.task_specifier.as_ref().map_or_else(
                    || error.into(),
                    |task_specifier| vt_plan::Error::NoTasksMatched(task_specifier.clone()).into(),
                ));
            }
        };
        entries.sort_unstable_by(|a, b| {
            a.task_display
                .package_name
                .cmp(&b.task_display.package_name)
                .then_with(|| a.task_display.task_name.cmp(&b.task_display.task_name))
        });

        let workspace_path = self.workspace_path();

        // Build items: current package tasks use unqualified names (no '#'),
        // other packages use qualified "package#task" names.
        // Interactive mode uses tree view (grouped by package); non-interactive is flat.
        let select_items: Vec<SelectItem> = entries
            .iter()
            .map(|entry| {
                let is_current =
                    current_package_path.as_ref() == Some(&entry.task_display.package_path);
                let label = if is_current {
                    entry.task_display.task_name.clone()
                } else {
                    vt_str::format!("{}", entry.task_display)
                };

                let group = if is_current {
                    None
                } else {
                    let rel_path = entry
                        .task_display
                        .package_path
                        .strip_prefix(&*workspace_path)
                        .ok()
                        .flatten()
                        .map_or_default(|p| Str::from(p.as_str()));
                    let pkg_name = &entry.task_display.package_name;
                    let display_path =
                        if rel_path.is_empty() { Str::from("workspace root") } else { rel_path };
                    Some(if pkg_name.is_empty() {
                        display_path
                    } else {
                        vt_str::format!("{pkg_name} ({display_path})")
                    })
                };
                let display_name = if is_interactive {
                    entry.task_display.task_name.clone()
                } else {
                    label.clone()
                };
                SelectItem { label, display_name, description: entry.command.clone(), group }
            })
            .collect();

        // Build header: interactive says "not found.", non-interactive adds
        // "Did you mean:" suffix only when there are fuzzy matches to show.
        let header = not_found_name.map(|name| {
            if is_interactive {
                vt_str::format!("Task \"{name}\" not found.")
            } else {
                let labels: Vec<&str> =
                    select_items.iter().map(|item| item.label.as_str()).collect();
                let has_suggestions = !vt_select::fuzzy_match(name, &labels).is_empty();
                if has_suggestions {
                    vt_str::format!("Task \"{name}\" not found. Did you mean:")
                } else {
                    vt_str::format!("Task \"{name}\" not found.")
                }
            }
        });

        let mut stdout = std::io::stdout();
        if !is_interactive {
            vt_select::print_list(
                &mut stdout,
                &vt_select::PrintListParams {
                    items: &select_items,
                    query: not_found_name,
                    header: header.as_deref(),
                },
            )?;
            return Err(SessionError::EarlyExit(if not_found_name.is_some() {
                // For `vp run typo`, return FAILURE status
                ExitStatus::FAILURE
            } else {
                // For bare `vp run`, return SUCCESS status
                ExitStatus::SUCCESS
            }));
        }

        let params = vt_select::SelectParams {
            items: &select_items,
            query: not_found_name,
            header: header.as_deref(),
            prompt: "Select a task (\u{2191}/\u{2193}, Enter to run, type to search):",
            page_size: 12,
        };

        let selected_index = match vt_select::select_interactive(&params, |state| {
            let milestone_name =
                vt_str::format!("task-select:{}:{}", state.query, state.selected_index);
            vt_pty_terminal_test_client::mark_milestone(&milestone_name);
        })? {
            vt_select::SelectOutcome::Selected(idx) => idx,
            vt_select::SelectOutcome::Cancelled => {
                return Err(SessionError::EarlyExit(ExitStatus(130)));
            }
        };

        // Interactive: print selected task and build a QueryPlanRequest using the
        // entry's filesystem path (not its display name) for package matching.
        let entry = &entries[selected_index];
        let selected_label = &select_items[selected_index].label;
        {
            use std::io::Write as _;

            use owo_colors::{OwoColorize as _, Stream};
            writeln!(
                stdout,
                "{}{}",
                "Selected task: ".if_supports_color(Stream::Stdout, |s| s.bold()),
                selected_label,
            )?;
        }

        let package_query =
            PackageQuery::containing_package(Arc::clone(&entry.task_display.package_path));
        Ok(QueryPlanRequest {
            query: TaskQuery {
                package_query,
                task_name: entry.task_display.task_name.clone(),
                include_explicit_deps: !run_command.flags.ignore_depends_on,
            },
            plan_options: PlanOptions {
                extra_args: run_command.additional_args.clone().into(),
                cache_override: run_command.flags.cache_override(),
                remote_cache_mode: run_command.flags.remote_cache.map(Into::into),
                concurrency_limit: None,
                parallel: false,
                bail: run_command.flags.bail(),
                // The selector path runs whatever the user picked interactively;
                // there is no `--filter` in play, so strict-mode does not apply.
                fail_if_no_match: false,
                // The selected task exists by construction.
                if_present: false,
            },
        })
    }

    /// Returns the execution cache, loading it on first access. This creates the cache
    /// folder, but doesn't open the database in it.
    ///
    /// # Errors
    ///
    /// Returns an error if the cache folder cannot be created.
    pub fn cache(&self) -> anyhow::Result<&ExecutionCache> {
        let no_backoff =
            self.envs.contains_key(EnvName::from_ref(OsStr::new(REMOTE_CACHE_NO_BACKOFF_ENV)));
        self.cache.get_or_try_init(|| {
            let tls = Arc::clone(&self.remote_cache_tls);
            ExecutionCache::load_from_path_with_remote(&self.cache_path, no_backoff, move || tls())
        })
    }

    pub fn workspace_path(&self) -> Arc<AbsolutePath> {
        Arc::clone(&self.workspace_path)
    }

    /// Path to the `last-summary.json` file inside the cache directory.
    fn summary_file_path(&self) -> AbsolutePathBuf {
        self.cache_path.join("last-summary.json")
    }

    /// Create a callback that persists the summary to `last-summary.json`.
    ///
    /// The returned closure captures the file path and handles errors internally
    /// (logging failures without propagating). It returns whether it saved the
    /// summary: it doesn't when the cache directory doesn't exist, such as
    /// after a task deleted it.
    fn make_summary_writer(&self) -> Box<dyn FnOnce(&LastRunSummary) -> bool> {
        let path = self.summary_file_path();
        Box::new(move |summary: &LastRunSummary| match summary.write_atomic(&path) {
            Ok(()) => true,
            Err(err) => {
                tracing::warn!("Failed to write summary to {}: {err}", path.as_path().display());
                false
            }
        })
    }

    /// Display the saved summary from the last run (`--last-details`).
    #[expect(
        clippy::print_stderr,
        reason = "--last-details error messages are user-facing diagnostics, not debug output"
    )]
    fn show_last_run_details(&self) -> Result<(), SessionError> {
        let path = self.summary_file_path();
        match LastRunSummary::read_from_path(&path) {
            Ok(Some(summary)) => {
                // `format_full_summary` decides colour vs plain text per
                // styled span via `ColorizeExt` (which consults
                // `supports-color`), so the buffer already matches the
                // terminal's capability and we write it to stdout directly.
                let buf = format_full_summary(&summary, RunKind::Real);
                {
                    use std::io::Write;
                    let mut stdout = std::io::stdout().lock();
                    stdout.write_all(&buf)?;
                    stdout.flush()?;
                }
                Err(SessionError::EarlyExit(ExitStatus(summary.exit_code)))
            }
            Ok(None) => {
                eprintln!("No previous run summary found. Run a task first to generate a summary.");
                Err(SessionError::EarlyExit(ExitStatus::FAILURE))
            }
            Err(ReadSummaryError::IncompatibleVersion) => {
                eprintln!(
                    "Summary data was saved by a different version of vite-task and cannot be read. \
                     Run a task to generate a new summary."
                );
                Err(SessionError::EarlyExit(ExitStatus::FAILURE))
            }
            Err(ReadSummaryError::Io(err)) => Err(err.into()),
        }
    }

    pub const fn envs(&self) -> &Arc<FxHashMap<EnvName<Arc<OsStr>>, Arc<OsStr>>> {
        &self.envs
    }

    pub const fn cwd(&self) -> &Arc<AbsolutePath> {
        &self.cwd
    }

    /// Execute a synthetic command with cache support.
    ///
    /// This is for executing a single command with cache before/without the entrypoint
    /// [`Session::main`]. In vite-plus, this is used for auto-install.
    ///
    /// Unlike `execute_graph` which uses the full graph reporter
    /// pipeline, this method uses a `PlainReporter` — a lightweight reporter with no
    /// summary, no stats tracking, and no graph awareness.
    ///
    /// The exit status is determined from the `execute_spawn` return value, not from
    /// the reporter.
    ///
    /// # Errors
    ///
    /// Returns an error if planning or execution of the synthetic command fails.
    #[tracing::instrument(level = "debug", skip_all)]
    pub async fn execute_synthetic(
        &self,
        synthetic_plan_request: SyntheticPlanRequest,
        cache_key: Arc<[Str]>,
        silent_if_cache_hit: bool,
    ) -> anyhow::Result<ExitStatus> {
        // Plan the synthetic execution — returns a SpawnExecution directly
        // (synthetic plans are always a single spawned process)
        let spawn_execution = vt_plan::plan_synthetic(
            &self.workspace_path,
            &self.cwd,
            synthetic_plan_request,
            cache_key,
            &self.glob_resolver,
            &self.extra_untracked_env,
        )?;

        // Initialize cache (needed for cache-aware execution)
        let cache = self.cache()?;

        // Create a plain (standalone) reporter — no graph awareness, no summary
        let plain_reporter = reporter::PlainReporter::new(
            silent_if_cache_hit,
            Box::new(std::io::stdout()),
            ColorSupport { stdout: stdout_supports_color(), stderr: stderr_supports_color() },
        );

        // Execute the spawn directly using the free function, bypassing the graph pipeline
        // Nothing cancels it: there is no Ctrl-C handler, and no other task.
        let scope =
            execute::cancel::CancelScope::root(&tokio_util::sync::CancellationToken::new(), true);
        let outcome = execute::execute_spawn(
            Box::new(plain_reporter),
            &spawn_execution,
            cache,
            &self.workspace_path,
            &self.cache_path,
            self.program_name.as_str(),
            RunKind::Real,
            FileCheck::First,
            &mut execute::slot::TaskSlot::unlimited(),
            scope.spawn_kill_token(),
            scope.stop_token(),
        )
        .await;
        // Nothing interrupts the upload, if any. The plain reporter has no
        // summary, so it isn't told about the upload or its result.
        cache.wait_for_uploads(&tokio_util::sync::CancellationToken::new()).await;
        match outcome {
            // Cache hit or process exited 0 — success. This is a real run,
            // so nothing is `WouldSpawn`.
            execute::SpawnOutcome::CacheHit
            | execute::SpawnOutcome::WouldSpawn
            | execute::SpawnOutcome::SpawnedSuccess => Ok(ExitStatus::SUCCESS),
            // Process ran but exited with non-zero status
            execute::SpawnOutcome::SpawnedFailed(code) =>
            {
                #[expect(
                    clippy::cast_sign_loss,
                    reason = "value is clamped to 1..=255, always positive"
                )]
                Ok(ExitStatus(code.get().clamp(1, 255) as u8))
            }
            // Infrastructure error — already reported through the reporter's finish().
            // Nothing cancels the tokens above, and a cancelled command wouldn't have run.
            execute::SpawnOutcome::InfraError | execute::SpawnOutcome::Cancelled => {
                Ok(ExitStatus::FAILURE)
            }
        }
    }

    /// The document `vp run --json` prints: every package and task in the workspace.
    ///
    /// Like listing the tasks, this loads every package's config. It also copies the JSON
    /// Schema that the document's `$schema` points to into the system temp dir.
    ///
    /// # Errors
    ///
    /// Returns an error if a package's config can't be loaded, a `dependsOn` entry names
    /// a task that doesn't exist, or the schema can't be written.
    pub async fn task_graph_json(&self) -> anyhow::Result<task_graph_json::TaskGraph> {
        let task_graph = self.task_graph().await?;
        let schema = task_graph_json::schema_url()
            .context("Failed to write the JSON Schema that `$schema` points to")?;
        Ok(task_graph_json::build(task_graph, &self.workspace_path, schema).await?)
    }

    /// Prints the task graph as JSON: indented in a terminal, on one line otherwise.
    async fn print_task_graph_json(&self) -> Result<(), SessionError> {
        let document = self.task_graph_json().await?;
        let mut stdout = std::io::stdout().lock();
        let pretty = stdout.is_terminal();
        json::write_document(&mut stdout, &document, pretty)?;
        Ok(())
    }

    /// The reporters of a run of `graph` that prints text: the lines of the `log` reporter,
    /// as a real or dry run (`run_kind`) prints them, and the summary.
    fn text_reporter(
        &self,
        run_command: &ResolvedRunCommand,
        graph: &ExecutionGraph,
        log: crate::cli::LogMode,
        run_kind: RunKind,
    ) -> Box<dyn reporter::GraphExecutionReporterBuilder> {
        let workspace_path = self.workspace_path();
        let writer: Box<dyn std::io::Write> = Box::new(std::io::stdout());

        // Detect color support once at the point where reporters are
        // constructed. The reporters and their pipe writers then strip
        // ANSI escapes from cached/replayed output if the terminal
        // can't render them. Detect per-stream so a redirected stdout
        // doesn't trigger stripping of an interactive stderr.
        let color_support =
            ColorSupport { stdout: stdout_supports_color(), stderr: stderr_supports_color() };

        let several_tasks = count_tasks(graph) > 1;
        let inner: Box<dyn reporter::GraphExecutionReporterBuilder> = match log {
            crate::cli::LogMode::Interleaved => Box::new(InterleavedReporterBuilder::new(
                Arc::clone(&workspace_path),
                writer,
                color_support,
                run_kind,
                several_tasks,
            )),
            crate::cli::LogMode::Labeled => Box::new(LabeledReporterBuilder::new(
                Arc::clone(&workspace_path),
                writer,
                color_support,
                several_tasks,
            )),
            crate::cli::LogMode::Grouped => Box::new(GroupedReporterBuilder::new(
                Arc::clone(&workspace_path),
                writer,
                color_support,
                several_tasks,
            )),
        };

        Box::new(SummaryReporterBuilder::new(
            inner,
            workspace_path,
            Box::new(std::io::stdout()),
            run_command.flags.verbose > 0,
            (run_kind == RunKind::Real).then(|| self.make_summary_writer()),
            self.program_name.clone(),
            run_kind,
        ))
    }

    /// The reporter that writes the run plan of `graph`, for
    /// `vp run --dry-run --json`, to `writer`: indented when `pretty` is set,
    /// on one line otherwise. It also copies the JSON Schema that the
    /// document's `$schema` points to into the system temp dir.
    ///
    /// # Errors
    ///
    /// Returns an error if the schema can't be written.
    fn run_plan_reporter(
        &self,
        graph: &ExecutionGraph,
        writer: Box<dyn std::io::Write>,
        pretty: bool,
    ) -> anyhow::Result<Box<dyn reporter::GraphExecutionReporterBuilder>> {
        let schema = json::schema_url(RUN_PLAN_SCHEMA)
            .context("Failed to write the JSON Schema that `$schema` points to")?;
        Ok(Box::new(JsonReporterBuilder::new(graph, &self.workspace_path, writer, pretty, schema)))
    }

    /// Plans execution from a CLI run command.
    ///
    /// # Errors
    ///
    /// Returns the clap error of an invalid combination of arguments, as `vp run` prints it,
    /// or an error if the command doesn't run tasks, the plan request cannot be parsed or
    /// planning fails.
    #[tracing::instrument(level = "debug", skip_all)]
    pub async fn plan_from_cli_run(
        &mut self,
        cwd: Arc<AbsolutePath>,
        command: RunCommand,
    ) -> Result<ExecutionGraph, PlanFromCliError> {
        let ResolvedCommand::Run(command) = command.resolve(&self.program_name)? else {
            return Err(PlanFromCliError::NotARun);
        };
        let (plan_result, _) = self.plan_from_cli_run_resolved(cwd, command).await?;
        Ok(plan_result.graph)
    }

    /// Internal: plans execution from a resolved run command.
    #[tracing::instrument(level = "debug", skip_all)]
    async fn plan_from_cli_run_resolved(
        &mut self,
        cwd: Arc<AbsolutePath>,
        command: crate::cli::ResolvedRunCommand,
    ) -> Result<(vt_plan::PlanResult, bool), vt_plan::Error> {
        let (query_plan_request, is_cwd_only) = match command.into_query_plan_request(&cwd) {
            Ok(result) => result,
            Err(crate::cli::CLITaskQueryError::MissingTaskSpecifier) => {
                return Err(vt_plan::Error::MissingTaskSpecifier);
            }
            Err(error) => {
                return Err(vt_plan::Error::ParsePlanRequest {
                    error: error.into(),
                    program: self.program_name.clone(),
                    args: Arc::default(),
                    cwd: Arc::clone(&cwd),
                });
            }
        };
        let task_graph = self.task_graph.get().await?;
        let plan_result = vt_plan::plan_query(
            query_plan_request,
            &self.workspace_path,
            &cwd,
            &self.envs,
            &mut self.plan_request_parser,
            task_graph,
            &self.glob_resolver,
        )
        .await?;
        Ok((plan_result, is_cwd_only))
    }

    /// Plan execution from a pre-built [`QueryPlanRequest`].
    ///
    /// Used by the interactive task selector, which constructs the request
    /// directly (bypassing CLI specifier parsing).
    async fn plan_from_query(
        &mut self,
        request: QueryPlanRequest,
    ) -> Result<ExecutionGraph, vt_plan::Error> {
        let cwd = Arc::clone(&self.cwd);
        let task_graph = self.task_graph.get().await?;
        let plan_result = vt_plan::plan_query(
            request,
            &self.workspace_path,
            &cwd,
            &self.envs,
            &mut self.plan_request_parser,
            task_graph,
            &self.glob_resolver,
        )
        .await?;
        Ok(plan_result.graph)
    }
}

/// Print `error` to stderr formatted as the `vp` CLI does:
///
/// ```text
/// error: <top-level message>
/// * <source>
/// * <source.source()>
/// ```
///
/// The `error:` prefix is bold red when stderr supports ANSI colors.
pub fn print_error(error: &anyhow::Error) {
    use std::io::Write as _;

    use owo_colors::{OwoColorize as _, Stream, Style};

    let prefix = "error:".if_supports_color(Stream::Stderr, |s| s.style(Style::new().red().bold()));
    let mut stderr = std::io::stderr().lock();
    let _ = write!(stderr, "{prefix} {error}");
    for source in error.chain().skip(1) {
        let _ = write!(stderr, "\n* {source}");
    }
    let _ = writeln!(stderr);
}

/// Whether stdout supports ANSI color output for the current process. Honors
/// `NO_COLOR`/`FORCE_COLOR` and detects TTY capability via the `supports-color`
/// crate. Result is cached for the process lifetime.
fn stdout_supports_color() -> bool {
    use std::sync::OnceLock;
    static CACHE: OnceLock<bool> = OnceLock::new();
    *CACHE.get_or_init(|| supports_color::on(supports_color::Stream::Stdout).is_some())
}

/// Whether stderr supports ANSI color output. Detected independently from
/// stdout so a redirected stdout (non-TTY) does not strip ANSI from a stderr
/// that is still an interactive terminal.
fn stderr_supports_color() -> bool {
    use std::sync::OnceLock;
    static CACHE: OnceLock<bool> = OnceLock::new();
    *CACHE.get_or_init(|| supports_color::on(supports_color::Stream::Stderr).is_some())
}

/// How many tasks of `graph` run a command, with those that a nested `vp run`
/// adds. The task that runs only that `vp run` doesn't count.
fn count_tasks(graph: &ExecutionGraph) -> usize {
    let mut count = 0;
    for task in graph.graph.node_weights() {
        let mut runs_command = false;
        for item in &task.items {
            match &item.kind {
                ExecutionItemKind::Leaf(_) => runs_command = true,
                ExecutionItemKind::Expanded(nested) => count += count_tasks(nested),
            }
        }
        count += usize::from(runs_command);
    }
    count
}

#[cfg(test)]
mod tests {
    use std::ffi::OsStr;

    use clap::Parser as _;
    use rustc_hash::FxHashMap;
    use vt_graph::config::{
        UserRunConfig, UserTaskConfig, UserTaskDefinition,
        user::{TopLevelCacheFields, UserTaskOptions},
    };
    use vt_plan::{ExecutionItemKind, LeafExecutionKind, plan_request::SyntheticPlanRequest};

    use super::*;

    #[derive(Debug)]
    struct VerbatimCommandHandler;

    #[async_trait::async_trait(?Send)]
    impl CommandHandler for VerbatimCommandHandler {
        async fn handle_command(
            &mut self,
            _command: &mut ScriptCommand,
        ) -> anyhow::Result<HandledCommand> {
            Ok(HandledCommand::Verbatim)
        }
    }

    #[derive(Debug)]
    struct SingleTaskConfigLoader {
        program: Str,
    }

    #[async_trait::async_trait(?Send)]
    impl UserConfigLoader for SingleTaskConfigLoader {
        async fn load_user_config_file(
            &self,
            _package_path: &AbsolutePath,
        ) -> anyhow::Result<Option<UserRunConfig>> {
            let mut tasks = FxHashMap::default();
            tasks.insert(
                Str::from("build"),
                UserTaskDefinition::Object(UserTaskConfig {
                    command: vt_graph::config::Command::Single(self.program.clone()),
                    options: UserTaskOptions {
                        cache_config: Some(UserCacheConfig::default()),
                        ..UserTaskOptions::default()
                    },
                    top_level_cache_fields: TopLevelCacheFields::default(),
                }),
            );
            Ok(Some(UserRunConfig { tasks: Some(tasks), ..UserRunConfig::default() }))
        }
    }

    fn env_map(pairs: &[(&str, &str)]) -> FxHashMap<EnvName<Arc<OsStr>>, Arc<OsStr>> {
        pairs
            .iter()
            .map(|(k, v)| (EnvName::new(Arc::from(OsStr::new(k))), Arc::from(OsStr::new(v))))
            .collect()
    }

    async fn plan_single_task(
        workspace: &Arc<AbsolutePath>,
        exe_name: &Str,
        envs: FxHashMap<EnvName<Arc<OsStr>>, Arc<OsStr>>,
        extra_untracked_env: Vec<Str>,
    ) -> ExecutionGraph {
        let mut handler = VerbatimCommandHandler;
        let mut loader = SingleTaskConfigLoader { program: exe_name.clone() };
        let mut session = Session::init_with(
            envs,
            Arc::clone(workspace),
            SessionConfig {
                command_handler: &mut handler,
                user_config_loader: &mut loader,
                program_name: Str::from("vt"),
                extra_untracked_env,
                remote_cache_tls: Arc::new(TlsConfig::default),
            },
        )
        .unwrap();

        let run_cmd = RunCommand::parse_from(["run", "build"]);
        session.plan_from_cli_run(Arc::clone(workspace), run_cmd).await.unwrap()
    }

    fn first_spawn(graph: &ExecutionGraph) -> &vt_plan::SpawnExecution {
        match &graph.graph.node_weights().next().unwrap().items[0].kind {
            ExecutionItemKind::Leaf(LeafExecutionKind::Spawn(spawn)) => spawn,
            other => panic!("expected leaf spawn, got {other:?}"),
        }
    }

    #[tokio::test]
    async fn session_extra_untracked_env_controls_cached_task_passthrough() {
        let temp = tempfile::tempdir().unwrap();
        std::fs::write(temp.path().join("package.json"), r#"{"name": "test-pkg"}"#).unwrap();
        let workspace: Arc<AbsolutePath> =
            AbsolutePathBuf::new(temp.path().to_path_buf()).unwrap().into();

        let exe = std::env::current_exe().unwrap();
        let exe_name = Str::from(exe.file_name().unwrap().to_str().unwrap());
        let path_val = exe.parent().unwrap().to_str().unwrap();

        let base_envs = env_map(&[
            ("PATH", path_val),
            ("VP_HOME", "/tmp/vp-home"),
            ("VP_REMOTE_CACHE_HEADER_AUTHORIZATION", "Bearer secret"),
            ("CUSTOM_EMBEDDER_VAR", "custom-value"),
        ]);

        // Without extra_untracked_env, VP_* and CUSTOM_* are stripped from cached tasks.
        let default_graph =
            plan_single_task(&workspace, &exe_name, base_envs.clone(), Vec::new()).await;
        let default_envs = &first_spawn(&default_graph).spawn_command.spawn_envs;
        assert!(!default_envs.contains_key(EnvName::from_ref(OsStr::new("VP_HOME"))));
        assert!(
            !default_envs.contains_key(EnvName::from_ref(OsStr::new(
                "VP_REMOTE_CACHE_HEADER_AUTHORIZATION"
            )))
        );
        assert!(!default_envs.contains_key(EnvName::from_ref(OsStr::new("CUSTOM_EMBEDDER_VAR"))));

        // With extra_untracked_env, configured patterns pass through without fingerprinting.
        let extra = vec![Str::from("VP_HOME"), Str::from("CUSTOM_*")];
        let custom_graph =
            plan_single_task(&workspace, &exe_name, base_envs.clone(), extra.clone()).await;
        let custom_spawn = first_spawn(&custom_graph);
        let custom_envs = &custom_spawn.spawn_command.spawn_envs;
        assert_eq!(
            custom_envs.get(EnvName::from_ref(OsStr::new("VP_HOME"))).map(AsRef::as_ref),
            Some(OsStr::new("/tmp/vp-home"))
        );
        assert_eq!(
            custom_envs
                .get(EnvName::from_ref(OsStr::new("CUSTOM_EMBEDDER_VAR")))
                .map(AsRef::as_ref),
            Some(OsStr::new("custom-value"))
        );
        assert!(
            !custom_envs.contains_key(EnvName::from_ref(OsStr::new(
                "VP_REMOTE_CACHE_HEADER_AUTHORIZATION"
            )))
        );
        let fingerprints =
            custom_spawn.cache_metadata.as_ref().unwrap().spawn_fingerprint.env_fingerprints();
        assert!(fingerprints.fingerprinted_envs.is_empty());

        // Standalone synthetic planning also honors session extra_untracked_env.
        let synthetic_spawn = vt_plan::plan_synthetic(
            &workspace,
            &workspace,
            SyntheticPlanRequest {
                program: Arc::from(OsStr::new(exe_name.as_str())),
                args: Arc::from([]),
                cache_config: UserCacheConfig::default(),
                envs: Arc::new(base_envs),
            },
            Arc::from([Str::from("synthetic-test")]),
            &GlobResolver::default(),
            &extra,
        )
        .unwrap();
        let synthetic_envs = &synthetic_spawn.spawn_command.spawn_envs;
        assert_eq!(
            synthetic_envs.get(EnvName::from_ref(OsStr::new("VP_HOME"))).map(AsRef::as_ref),
            Some(OsStr::new("/tmp/vp-home"))
        );
        assert!(
            !synthetic_envs.contains_key(EnvName::from_ref(OsStr::new(
                "VP_REMOTE_CACHE_HEADER_AUTHORIZATION"
            )))
        );
    }
}
