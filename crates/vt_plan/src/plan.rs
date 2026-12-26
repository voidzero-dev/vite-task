#[expect(
    clippy::disallowed_types,
    reason = "Path is needed for cd command argument and error reporting"
)]
use std::path::Path;
use std::{
    borrow::Cow,
    collections::BTreeMap,
    env::home_dir,
    ffi::OsStr,
    sync::{Arc, LazyLock},
};

use futures_util::FutureExt;
use rustc_hash::FxHashMap;
use vt_casefold::EnvName;
use vt_graph::{
    TaskId, TaskNode, TaskSource,
    config::{
        CacheConfig, EnabledCacheConfig, GlobResolver, ResolvedGlobConfig,
        ResolvedGlobalCacheConfig, ResolvedTaskOptions,
        user::{UserCacheConfig, UserTaskOptions},
    },
    query::TaskQuery,
};
use vt_path::{AbsolutePath, AbsolutePathBuf, RelativePathBuf, relative::InvalidPathDataError};
use vt_shell::{TaskParsedCommand, try_parse_as_and_list};
use vt_str::Str;

use crate::{
    ExecutionItem, ExecutionItemDisplay, ExecutionItemKind, LeafExecutionKind, PlanContext,
    SpawnCommand, SpawnExecution, TaskExecution,
    cache_metadata::{CacheMetadata, ExecutionCacheKey, ProgramFingerprint, SpawnFingerprint},
    envs::{EnvFingerprints, EnvValueHash, MARKER_ENV_NAME},
    error::{CdCommandError, Error, PathFingerprintError, PathFingerprintErrorKind, PathType},
    execution_graph::{ExecutionGraph, ExecutionNodeIndex, InnerExecutionGraph},
    in_process::InProcessExecution,
    path_env::get_path_env,
    plan_request::{
        CacheOverride, PlanOptions, PlanRequest, QueryPlanRequest, ScriptCommand,
        SyntheticPlanRequest,
    },
    remote_cache::{self, ResolvedRemoteCacheConfig},
    resolve_cache_with_override,
};

/// Locate the executable path for a given program name in the provided envs and cwd.
fn which(
    program: &Arc<OsStr>,
    envs: &FxHashMap<EnvName<Arc<OsStr>>, Arc<OsStr>>,
    cwd: &Arc<AbsolutePath>,
) -> Result<Arc<AbsolutePath>, crate::error::WhichError> {
    let path_env = get_path_env(envs);
    let executable_path = which::which_in(program, path_env, cwd.as_path()).map_err(|err| {
        crate::error::WhichError {
            program: Arc::clone(program),
            path_env: path_env.map(Arc::clone),
            cwd: Arc::clone(cwd),
            error: err,
        }
    })?;
    Ok(AbsolutePathBuf::new(executable_path)
        .expect("path returned by which::which_in should always be absolute")
        .into())
}

/// Compute the effective cache config for a task, applying the global cache config.
///
/// The task graph stores per-task cache config without applying the global kill switch.
/// This function applies the global config at plan time, checking `cache.scripts` for
/// package.json scripts and `cache.tasks` for task-map entries.
fn effective_cache_config(
    task_cache_config: Option<&CacheConfig>,
    source: TaskSource,
    resolved_global_cache: &ResolvedGlobalCacheConfig,
) -> Option<CacheConfig> {
    let enabled = match source {
        TaskSource::PackageJsonScript => resolved_global_cache.scripts,
        TaskSource::TaskConfig => resolved_global_cache.tasks,
    };
    if enabled { task_cache_config.cloned() } else { None }
}

/// - `with_hooks`: whether to look up `preX`/`postX` lifecycle hooks for this task.
///   `false` when the task itself is being executed as a hook, so that hooks are
///   never expanded more than one level deep (matching npm behavior).
#[expect(clippy::too_many_lines, reason = "sequential planning steps are clearer in one function")]
async fn plan_task_as_execution_node(
    task_node: &TaskNode,
    mut context: PlanContext<'_, '_>,
    with_hooks: bool,
) -> Result<TaskExecution, Error> {
    // Check for recursions in the task call stack.
    context.check_recursion(&task_node.id)?;

    let package_path = &task_node.task_display.package_path;
    // Prepend {package_path}/node_modules/.bin to PATH
    let package_node_modules_bin_path = package_path.join("node_modules").join(".bin");
    if let Err(join_paths_error) = context.prepend_path(&package_node_modules_bin_path) {
        return Err(Error::AddNodeModulesBinPath { join_paths_error });
    }

    let mut items = Vec::<ExecutionItem>::new();

    // Expand pre/post hooks (`preX`/`postX`) for package.json scripts.
    // Hooks are never expanded more than one level deep (matching npm behavior): when planning a
    // hook script, `with_hooks` is false so it won't look for its own pre/post hooks.
    // Resolve the flag once before any mutable borrow of `context` (duplicate() needs &mut).
    let pre_post_scripts_enabled =
        with_hooks && context.indexed_task_graph().pre_post_scripts_enabled();
    let pre_hook = if pre_post_scripts_enabled {
        context.indexed_task_graph().get_script_hook(task_node, "pre").await?
    } else {
        None
    };
    if let Some(pre_hook) = pre_hook {
        let mut pre_context = context.duplicate();
        // Extra args (e.g. `vt run test --coverage`) must not be forwarded to hooks.
        pre_context.set_extra_args(Arc::new([]));
        let pre_execution =
            Box::pin(plan_task_as_execution_node(pre_hook, pre_context, false)).await?;
        items.extend(pre_execution.items);
    }

    // Use task's resolved cwd for display (from task config's cwd option)
    let mut cwd = Arc::clone(&task_node.resolved_config.resolved_options.cwd);

    // TODO: variable expansion (https://crates.io/crates/shellexpand) BEFORE parsing
    let commands = &task_node.resolved_config.commands;
    for (command_item_index, command) in commands.iter().enumerate() {
        let command_str = command.as_str();
        let is_last_command = command_item_index + 1 == commands.len();
        // Try to parse the command string as a list of subcommands separated by `&&`
        if let Some(parsed_subcommands) = try_parse_as_and_list(command_str)
            // Only a shell can tell where `cd packages/*` leads, and the commands after
            // it run there, so the shell runs all of them. It can't do that for later
            // entries of a command list, so there the glob stays literal and the next
            // command fails, instead of running in the wrong directory.
            && !(is_last_command
                && parsed_subcommands
                    .iter()
                    .any(|(and_item, _)| and_item.program == "cd" && shell_expands_globs(and_item)))
        {
            let and_item_count = parsed_subcommands.len();
            for (and_item_index, (and_item, add_item_span)) in
                parsed_subcommands.into_iter().enumerate()
            {
                // Duplicate the context before modifying it for each and_item
                let mut context = context.duplicate();
                context.push_stack_frame(task_node.id.clone(), add_item_span.clone());

                // This command's env context: extend the planning context with
                // the command's prefix envs (`FOO=1 tool ...`). Everything that
                // interprets the command reads this one context: program
                // lookup, plan-request callbacks, nested-run planning, and
                // cached execution metadata. The per-and-item duplicate
                // above scopes the extension to this command, matching shell
                // semantics (`FOO=1 a && b` does not set `FOO` for `b`).
                context.add_envs(and_item.envs.iter());

                let shell_expands_globs = shell_expands_globs(&and_item);
                let mut args = and_item.args;
                let extra_args = if is_last_command && and_item_index == and_item_count - 1 {
                    // For the last and_item of the last command, append extra args from the plan context
                    Arc::clone(context.extra_args())
                } else {
                    Arc::new([])
                };
                args.extend(extra_args.iter().cloned());

                // Handle `cd` builtin command
                if and_item.program == "cd" {
                    #[expect(
                        clippy::disallowed_types,
                        reason = "Path is needed for std::env::home_dir return type and AbsolutePath::join"
                    )]
                    let cd_target: Cow<'_, Path> = match args.as_slice() {
                        // No args, go to home directory
                        [] => home_dir()
                            .ok_or(Error::CdCommand(CdCommandError::NoHomeDirectory))?
                            .into(),
                        [dir] => Path::new(dir.as_str()).into(),
                        _ => {
                            return Err(Error::CdCommand(CdCommandError::TooManyArgs));
                        }
                    };
                    cwd = cwd.join(cd_target.as_ref()).into();
                    continue;
                }

                // Build execution display
                let execution_item_display = ExecutionItemDisplay {
                    command: {
                        let mut command = Str::from(&command_str[add_item_span.clone()]);
                        for arg in extra_args.iter() {
                            command.push(' ');
                            command.push_str(shell_escape::escape(arg.as_str().into()).as_ref());
                        }
                        command
                    },
                    cwd: Arc::clone(&cwd),
                    task_display: task_node.task_display.clone(),
                };

                // Check for builtin commands like `echo ...`
                if !shell_expands_globs
                    && let Some(builtin_execution) = InProcessExecution::get_builtin_execution(
                        &and_item.program,
                        args.iter(),
                        &cwd,
                    )
                {
                    items.push(ExecutionItem {
                        execution_item_display,
                        kind: ExecutionItemKind::Leaf(LeafExecutionKind::InProcess(
                            builtin_execution,
                        )),
                    });
                    continue;
                }

                // Create execution cache key for this and_item
                let task_execution_cache_key = ExecutionCacheKey::UserTask {
                    task_name: task_node.task_display.task_name.clone(),
                    command_item_index,
                    and_item_index,
                    extra_args: Arc::clone(&extra_args),
                    package_path: strip_prefix_for_cache(package_path, context.workspace_path())
                        .map_err(|kind| PathFingerprintError {
                            kind,
                            path_type: PathType::PackagePath,
                        })?,
                };

                // Try to parse the args of an and_item to a plan request like `run -r build`
                let envs = Arc::clone(context.envs());
                let mut script_command = ScriptCommand {
                    program: and_item.program.clone(),
                    args: args.into(),
                    envs,
                    cwd: Arc::clone(&cwd),
                };
                let mut plan_request =
                    context.callbacks().get_plan_request(&mut script_command).await.map_err(
                        |error| Error::ParsePlanRequest {
                            program: script_command.program.clone(),
                            args: Arc::clone(&script_command.args),
                            cwd: Arc::clone(&script_command.cwd),
                            error,
                        },
                    )?;

                // Run the command's source text in a shell that expands its globs. The task
                // runner's own commands stay out of the shell and keep their globs, because
                // they match `--filter` patterns themselves.
                if shell_expands_globs {
                    let args = shell_args(execution_item_display.command.clone());
                    match &mut plan_request {
                        None => {
                            script_command.program = Str::from(POSIX_SHELL);
                            script_command.args = args;
                            script_command.cwd = Arc::clone(&cwd);
                        }
                        // Keep the synthetic task's cache config and envs. Its cwd may come
                        // from the command's own arguments, like `vp -C <dir>`, which the
                        // command applies again when the shell runs it.
                        Some(PlanRequest::Synthetic(synthetic)) => {
                            synthetic.program = Arc::from(OsStr::new(POSIX_SHELL));
                            synthetic.args = args;
                            script_command.cwd = Arc::clone(&cwd);
                        }
                        Some(PlanRequest::Query(_) | PlanRequest::TaskRunner(_)) => {}
                    }
                }

                let execution_item_kind: ExecutionItemKind = match plan_request {
                    // Expand task query like `vp run -r build`
                    Some(PlanRequest::Query(query_plan_request)) => {
                        // Skip rule: skip if this nested query is the same as the parent expansion.
                        // This handles workspace root tasks like `"build": "vp run -r build"` —
                        // re-entering the same query would just re-expand the same tasks.
                        //
                        // The comparison is on TaskQuery only (package_query + task_name +
                        // include_explicit_deps). Extra args live in PlanOptions, so
                        // `vp run -r build extra_arg` still matches `vp run -r build`.
                        // Conversely, `cd packages/a && vp run build` does NOT match a
                        // parent `vp run build` from root because `cd` changes the cwd,
                        // producing a different ContainingPackage in the PackageQuery.
                        if query_plan_request.query == *context.parent_query() {
                            continue;
                        }

                        // Save task name before consuming the request
                        let task_name = query_plan_request.query.task_name.clone();
                        let QueryPlanRequest { query, plan_options } = query_plan_request;
                        let if_present = plan_options.if_present;
                        let query = Arc::new(query);
                        let nested_plan =
                            plan_query_request(Arc::clone(&query), plan_options, context)
                                .await
                                .map_err(|error| Error::NestPlan {
                                    task_display: task_node.task_display.clone(),
                                    command: Str::from(&command_str[add_item_span.clone()]),
                                    error: Box::new(error),
                                })?;
                        // Two empty-graph cases:
                        //   1. The nested filter selected no packages (`no_packages_matched`):
                        //      treat as a no-op so a script's `vp run --filter X build` does
                        //      not break when X happens to match nothing. The planner has
                        //      already printed any per-filter warnings.
                        //   2. Packages were selected but none have the task: a no-op with
                        //      `--if-present`; otherwise there is no task selector in a
                        //      nested context, so surface NoTasksMatched.
                        if nested_plan.graph.graph.node_count() == 0
                            && !nested_plan.no_packages_matched
                            && !if_present
                        {
                            return Err(Error::NestPlan {
                                task_display: task_node.task_display.clone(),
                                command: Str::from(&command_str[add_item_span]),
                                error: Box::new(Error::NoTasksMatched(task_name)),
                            });
                        }
                        ExecutionItemKind::Expanded(nested_plan.graph)
                    }
                    // Synthetic task (from CommandHandler), or the task runner's own command
                    Some(
                        PlanRequest::Synthetic(synthetic_plan_request)
                        | PlanRequest::TaskRunner(synthetic_plan_request),
                    ) => {
                        let task_effective_cache = effective_cache_config(
                            task_node.resolved_config.resolved_options.cache_config.as_ref(),
                            task_node.source,
                            context.resolved_global_cache(),
                        );
                        let parent_cache_config = task_effective_cache
                            .as_ref()
                            .map_or(ParentCacheConfig::Disabled, |config| {
                                ParentCacheConfig::Inherited(config.clone())
                            });
                        let spawn_execution = plan_synthetic_request(
                            context.workspace_path(),
                            &and_item.envs,
                            synthetic_plan_request,
                            Some(task_execution_cache_key),
                            &script_command.cwd,
                            package_path,
                            parent_cache_config,
                            context.resolved_remote_cache(),
                            context.glob_resolver(),
                        )?;
                        ExecutionItemKind::Leaf(LeafExecutionKind::Spawn(spawn_execution))
                    }
                    // Normal 3rd party tool command (like `tsc --noEmit`), using potentially mutated script_command
                    None => {
                        let program_path = which(
                            &OsStr::new(&script_command.program).into(),
                            &script_command.envs,
                            &script_command.cwd,
                        )?;
                        let (program_path, spawn_args) =
                            crate::ps1_shim::rewrite_cmd_shim_with_args(
                                program_path,
                                script_command.args,
                                &script_command.cwd,
                                context.workspace_path(),
                            );
                        let resolved_options = ResolvedTaskOptions {
                            cwd: Arc::clone(&script_command.cwd),
                            cache_config: effective_cache_config(
                                task_node.resolved_config.resolved_options.cache_config.as_ref(),
                                task_node.source,
                                context.resolved_global_cache(),
                            ),
                        };
                        let spawn_execution = plan_spawn_execution(
                            context.workspace_path(),
                            Some(task_execution_cache_key),
                            &and_item.envs,
                            &resolved_options,
                            context.resolved_remote_cache(),
                            &script_command.envs,
                            program_path,
                            spawn_args,
                        )?;
                        ExecutionItemKind::Leaf(LeafExecutionKind::Spawn(spawn_execution))
                    }
                };
                items.push(ExecutionItem { execution_item_display, kind: execution_item_kind });
            }
        } else {
            let mut context = context.duplicate();
            context.push_stack_frame(task_node.id.clone(), 0..command_str.len());

            let extra_args =
                if is_last_command { Arc::clone(context.extra_args()) } else { Arc::new([]) };

            let execution_item_display = ExecutionItemDisplay {
                command: command_str.into(),
                cwd: Arc::clone(&cwd),
                task_display: task_node.task_display.clone(),
            };

            let mut script = Str::from(command_str);
            for arg in extra_args.iter() {
                script.push(' ');
                script.push_str(shell_escape::escape(arg.as_str().into()).as_ref());
            }

            let resolved_options = ResolvedTaskOptions {
                cwd: Arc::clone(&cwd),
                cache_config: effective_cache_config(
                    task_node.resolved_config.resolved_options.cache_config.as_ref(),
                    task_node.source,
                    context.resolved_global_cache(),
                ),
            };
            let spawn_execution = plan_spawn_execution(
                context.workspace_path(),
                Some(ExecutionCacheKey::UserTask {
                    task_name: task_node.task_display.task_name.clone(),
                    command_item_index,
                    and_item_index: 0,
                    extra_args: Arc::clone(&extra_args),
                    package_path: strip_prefix_for_cache(package_path, context.workspace_path())
                        .map_err(|kind| PathFingerprintError {
                            kind,
                            path_type: PathType::PackagePath,
                        })?,
                }),
                &BTreeMap::new(),
                &resolved_options,
                context.resolved_remote_cache(),
                context.envs(),
                Arc::clone(&*SHELL_PROGRAM_PATH),
                shell_args(script),
            )?;
            items.push(ExecutionItem {
                execution_item_display,
                kind: ExecutionItemKind::Leaf(LeafExecutionKind::Spawn(spawn_execution)),
            });
        }
    }

    // Expand post-hook (`postX`) for package.json scripts.
    let post_hook = if pre_post_scripts_enabled {
        context.indexed_task_graph().get_script_hook(task_node, "post").await?
    } else {
        None
    };
    if let Some(post_hook) = post_hook {
        let mut post_context = context.duplicate();
        // Extra args must not be forwarded to hooks.
        post_context.set_extra_args(Arc::new([]));
        let post_execution =
            Box::pin(plan_task_as_execution_node(post_hook, post_context, false)).await?;
        items.extend(post_execution.items);
    }

    Ok(TaskExecution { task_display: task_node.task_display.clone(), items })
}

const POSIX_SHELL: &str = "/bin/sh";

#[expect(clippy::disallowed_types, reason = "PathBuf needed for which fallback path")]
static SHELL_PROGRAM_PATH: LazyLock<Arc<AbsolutePath>> = LazyLock::new(|| {
    if cfg!(target_os = "windows") {
        AbsolutePathBuf::new(
            which::which("cmd.exe")
                .unwrap_or_else(|_| std::path::PathBuf::from("C:\\Windows\\System32\\cmd.exe")),
        )
        .unwrap()
        .into()
    } else {
        AbsolutePath::new(POSIX_SHELL).unwrap().into()
    }
});

static SHELL_ARGS: &[&str] =
    if cfg!(target_os = "windows") { &["/d", "/s", "/c"] } else { &["-c"] };

/// Whether the shell that runs scripts expands globs in `command`. `cmd.exe` never does:
/// it passes them on for the program to expand.
const fn shell_expands_globs(command: &TaskParsedCommand) -> bool {
    cfg!(unix) && command.has_unquoted_glob
}

/// The arguments that make [`SHELL_PROGRAM_PATH`] run `script`.
fn shell_args(script: Str) -> Arc<[Str]> {
    SHELL_ARGS.iter().map(|s| Str::from(*s)).chain(std::iter::once(script)).collect()
}

/// Cache configuration inherited from the parent task that contains a synthetic command.
///
/// When a synthetic task (e.g., `vp lint` expanding to `oxlint`) appears inside a
/// user-defined task's script, the parent task's cache configuration should constrain
/// the synthetic task's caching behavior.
pub enum ParentCacheConfig<'a> {
    /// No parent task (top-level synthetic command like `vp lint` run directly).
    /// The synthetic task uses its own default cache configuration, plus any
    /// session-level extra untracked env patterns.
    None { extra_untracked_env: &'a [Str] },

    /// Parent task has caching disabled (`cache: false` or `cache.scripts` not enabled).
    /// The synthetic task should also have caching disabled.
    Disabled,

    /// Parent task has caching enabled with this configuration.
    /// The synthetic task inherits this config, merged with its own additions.
    Inherited(CacheConfig),
}

/// Resolves the effective cache configuration for a synthetic task by combining
/// the parent task's cache config with the synthetic command's own additions.
///
/// Synthetic tasks (e.g., `vp lint` → `oxlint`) may declare their own cache-related
/// env requirements (e.g., `untracked_env` for env-test). When a parent task
/// exists, its cache config takes precedence:
/// - If the parent disables caching, the synthetic task is also uncached.
/// - If the parent enables caching but the synthetic disables it, caching is disabled.
/// - If both parent and synthetic enable caching, the synthetic inherits the parent's
///   env config and merges in any additional envs the synthetic command needs.
/// - If there is no parent (top-level invocation), the synthetic task's own
///   [`UserCacheConfig`] is resolved with defaults.
fn resolve_synthetic_cache_config(
    parent: ParentCacheConfig<'_>,
    synthetic_cache_config: UserCacheConfig,
    package_dir: &AbsolutePath,
    workspace_path: &AbsolutePath,
    glob_resolver: &GlobResolver,
) -> Result<Option<CacheConfig>, Error> {
    match parent {
        ParentCacheConfig::None { extra_untracked_env } => {
            // Top-level: resolve from synthetic's own config
            Ok(ResolvedTaskOptions::resolve(
                UserTaskOptions {
                    cache_config: Some(synthetic_cache_config),
                    cwd_relative_to_package: None,
                    depends_on: None,
                },
                &package_dir.into(),
                workspace_path,
                glob_resolver,
                extra_untracked_env,
            )
            .map_err(Error::ResolveTaskConfig)?
            .cache_config)
        }
        ParentCacheConfig::Disabled => Ok(Option::None),
        ParentCacheConfig::Inherited(mut parent_config) => {
            // Cache is enabled only if both parent and synthetic want it.
            // Merge synthetic's additions into parent's config.
            Ok(match synthetic_cache_config.into_enabled() {
                Option::None => Option::None,
                Some(enabled_cache_config) => {
                    let EnabledCacheConfig { env, untracked_env, input, output, remote } =
                        enabled_cache_config;
                    parent_config.remote_cache_allowed &= remote.unwrap_or(true);
                    parent_config.env_config.fingerprinted_envs.extend(env.unwrap_or_default());
                    parent_config
                        .env_config
                        .untracked_env
                        .extend(untracked_env.unwrap_or_default());

                    if let Some(input) = input {
                        let synthetic_input = ResolvedGlobConfig::from_user_config(
                            Some(&input),
                            package_dir,
                            workspace_path,
                            glob_resolver,
                        )
                        .map_err(Error::ResolveTaskConfig)?;
                        // Merge globs but preserve the parent's includes_auto —
                        // the user's explicit choice takes precedence
                        // over the synthetic handler's preference.
                        parent_config
                            .input_config
                            .positive_globs
                            .extend(synthetic_input.positive_globs);
                        parent_config
                            .input_config
                            .negative_globs
                            .extend(synthetic_input.negative_globs);
                    }

                    if let Some(output) = output {
                        let synthetic_output = ResolvedGlobConfig::from_user_output_config(
                            Some(&output),
                            package_dir,
                            workspace_path,
                            glob_resolver,
                        )
                        .map_err(Error::ResolveTaskConfig)?;
                        parent_config
                            .output_config
                            .positive_globs
                            .extend(synthetic_output.positive_globs);
                        parent_config
                            .output_config
                            .negative_globs
                            .extend(synthetic_output.negative_globs);
                    }

                    Some(parent_config)
                }
            })
        }
    }
}

#[expect(
    clippy::too_many_arguments,
    reason = "remote policy is separate from local cache configuration"
)]
pub fn plan_synthetic_request(
    workspace_path: &Arc<AbsolutePath>,
    prefix_envs: &BTreeMap<EnvName<Str>, Str>,
    synthetic_plan_request: SyntheticPlanRequest,
    execution_cache_key: Option<ExecutionCacheKey>,
    cwd: &Arc<AbsolutePath>,
    package_dir: &AbsolutePath,
    parent_cache_config: ParentCacheConfig<'_>,
    resolved_remote_cache: Option<&ResolvedRemoteCacheConfig>,
    glob_resolver: &GlobResolver,
) -> Result<SpawnExecution, Error> {
    let SyntheticPlanRequest { program, args, cache_config, envs } = synthetic_plan_request;

    let program_path = which(&program, &envs, cwd)?;
    let (program_path, args) =
        crate::ps1_shim::rewrite_cmd_shim_with_args(program_path, args, cwd, workspace_path);
    let resolved_cache_config = resolve_synthetic_cache_config(
        parent_cache_config,
        cache_config,
        package_dir,
        workspace_path,
        glob_resolver,
    )?;
    let resolved_options =
        ResolvedTaskOptions { cwd: Arc::clone(cwd), cache_config: resolved_cache_config };

    plan_spawn_execution(
        workspace_path,
        execution_cache_key,
        prefix_envs,
        &resolved_options,
        resolved_remote_cache,
        &envs,
        program_path,
        args,
    )
}

fn strip_prefix_for_cache(
    path: &Arc<AbsolutePath>,
    workspace_path: &Arc<AbsolutePath>,
) -> Result<RelativePathBuf, PathFingerprintErrorKind> {
    match path.strip_prefix(workspace_path) {
        Ok(Some(rel_path)) => Ok(rel_path),
        Ok(None) => Err(PathFingerprintErrorKind::PathOutsideWorkspace {
            path: Arc::clone(path),
            workspace_path: Arc::clone(workspace_path),
        }),
        Err(err) => Err(PathFingerprintErrorKind::NonPortableRelativePath {
            path: err.stripped_path.into(),
            error: err.invalid_path_data_error,
        }),
    }
}

#[expect(
    clippy::needless_pass_by_value,
    reason = "program_path ownership is needed for Arc construction"
)]
#[expect(
    clippy::too_many_arguments,
    reason = "remote policy is separate from local cache configuration"
)]
fn plan_spawn_execution(
    workspace_path: &Arc<AbsolutePath>,
    execution_cache_key: Option<ExecutionCacheKey>,
    prefix_envs: &BTreeMap<EnvName<Str>, Str>,
    resolved_task_options: &ResolvedTaskOptions,
    resolved_remote_cache: Option<&ResolvedRemoteCacheConfig>,
    envs: &Arc<FxHashMap<EnvName<Arc<OsStr>>, Arc<OsStr>>>,
    program_path: Arc<AbsolutePath>,
    args: Arc<[Str]>,
) -> Result<SpawnExecution, Error> {
    let cwd = Arc::clone(&resolved_task_options.cwd);

    // Keep `PWD` in line with the directory the task runs in, as a shell
    // `cd` would — both in the spawned process and in `unfiltered_envs` (so
    // runner-aware IPC `getEnv("PWD")` agrees with `process.env.PWD`).
    // Otherwise a task run from another directory (`-r`, `pkg#task`, the `cwd`
    // option, or a `cd` in its command) inherits the caller's `PWD`, and tools
    // that check it against the real working directory complain. Only an
    // inherited `PWD` that isn't overridden by a prefix assignment
    // (`PWD=… command`) is replaced, so none is added where the caller had
    // none. Set before `EnvFingerprints::resolve` so a task that lists `PWD`
    // in `env` fingerprints the value it sees.
    //
    // `cwd` can end with a separator: a task of the package at the workspace
    // root runs in the workspace root joined with an empty relative path, and
    // a `cwd` option or a `cd` target can be written with one. A shell never
    // sets `PWD` that way, so compare as paths, which ignore a trailing
    // separator, and set the value without it. `Components::as_path` drops
    // trailing separators but keeps a root such as `/` or `C:\`.
    let mut envs = Arc::clone(envs);
    let pwd_key = EnvName::from_ref(OsStr::new("PWD"));
    if !prefix_envs.contains_key(pwd_key)
        && envs.get(pwd_key).is_some_and(|existing| {
            AbsolutePath::new(&**existing).is_none_or(|existing| existing != &*cwd)
        })
        && let Some(pwd) = Arc::make_mut(&mut envs).get_mut(pwd_key)
    {
        *pwd = Arc::from(cwd.as_path().components().as_path().as_os_str());
    }

    // The child env starts from the full context and is filtered in place by
    // `EnvFingerprints::resolve` below.
    let mut spawn_envs = (*envs).clone();

    let mut resolved_cache_metadata = None;
    if let Some(cache_config) = &resolved_task_options.cache_config {
        // Resolve envs according cache configs
        let mut env_fingerprints =
            EnvFingerprints::resolve(&mut spawn_envs, &cache_config.env_config)
                .map_err(Error::ResolveEnv)?;

        // Add prefix envs to fingerprinted envs. This map compares names
        // exactly, so first remove any entry for the same variable spelled
        // differently, like `foo` for `Foo=1` on Windows.
        let fingerprinted_envs = &mut env_fingerprints.fingerprinted_envs;
        for (name, value) in prefix_envs {
            fingerprinted_envs.retain(|existing, _| EnvName::from_ref(existing) != name);
            fingerprinted_envs.insert(name.inner().clone(), EnvValueHash::new(value.as_str()));
        }

        let program_fingerprint = match strip_prefix_for_cache(&program_path, workspace_path) {
            Ok(relative_program_path) => {
                ProgramFingerprint::InsideWorkspace { relative_program_path }
            }
            Err(PathFingerprintErrorKind::PathOutsideWorkspace { path, .. }) => {
                let program_name_os_str = path.as_path().file_name().unwrap_or_default();
                #[expect(
                    clippy::manual_let_else,
                    reason = "? operator doesn't apply since early return has a different error type"
                )]
                let program_name_str = match program_name_os_str.to_str() {
                    Some(s) => s,
                    None => {
                        #[expect(
                            clippy::disallowed_types,
                            reason = "Arc<Path> for non-UTF-8 path data in error"
                        )]
                        return Err(PathFingerprintError {
                            kind: PathFingerprintErrorKind::NonPortableRelativePath {
                                path: Path::new(program_name_os_str).into(),
                                error: InvalidPathDataError::NonUtf8,
                            },
                            path_type: PathType::Program,
                        }
                        .into());
                    }
                };
                ProgramFingerprint::OutsideWorkspace { program_name: program_name_str.into() }
            }
            Err(err) => {
                return Err(PathFingerprintError { kind: err, path_type: PathType::Program }.into());
            }
        };

        let spawn_fingerprint: SpawnFingerprint = SpawnFingerprint {
            cwd: strip_prefix_for_cache(&cwd, workspace_path)
                .map_err(|kind| PathFingerprintError { kind, path_type: PathType::Cwd })?,
            program_fingerprint,
            args: Arc::clone(&args),
            env_fingerprints,
        };
        if let Some(execution_cache_key) = execution_cache_key {
            resolved_cache_metadata = Some(CacheMetadata {
                spawn_fingerprint,
                execution_cache_key,
                input_config: cache_config.input_config.clone(),
                output_config: cache_config.output_config.clone(),
                remote_cache: if cache_config.remote_cache_allowed {
                    resolved_remote_cache.cloned()
                } else {
                    None
                },
                unfiltered_envs: envs,
            });
        }
    }

    // Mark the child as task-spawned. Set after `EnvFingerprints::resolve` has
    // filtered `spawn_envs`, so a task's `env`/`untrackedEnv` patterns cannot
    // drop it, and always to `1`, so a stale value in the parent environment
    // cannot make a task look like it was invoked directly. A prefix
    // assignment (`VP_RUN=… command`) still wins: those are applied below.
    spawn_envs.insert(EnvName::new(OsStr::new(MARKER_ENV_NAME).into()), OsStr::new("1").into());

    // Add prefix envs to spawn envs. Inserting keeps an existing key's
    // spelling, so remove the entry first: the task then sees the
    // assignment's spelling, which is the one fingerprinted above.
    for (name, value) in prefix_envs {
        let name = EnvName::new(Arc::<OsStr>::from(OsStr::new(name.inner().as_str())));
        spawn_envs.remove(&name);
        spawn_envs.insert(name, OsStr::new(value.as_str()).into());
    }

    Ok(SpawnExecution {
        spawn_command: SpawnCommand {
            program_path,
            args: Arc::clone(&args),
            cwd,
            spawn_envs: Arc::new(spawn_envs.into_iter().collect()),
        },
        cache_metadata: resolved_cache_metadata,
    })
}

/// Expand the parsed task request (like `run -r build`/`lint`) into an execution graph.
///
/// Builds a `DiGraph` of task executions, then validates it is acyclic via
/// `ExecutionGraph::try_from_graph`. Returns `CycleDependencyDetected` if a cycle is found.
///
/// **Prune rule:** If the expanding task (the task whose command triggered
/// this nested query) appears in the expansion result, it is pruned from the graph
/// and its predecessors are wired directly to its successors. This prevents
/// workspace root tasks like `"build": "vp run -r build"` from infinitely
/// re-expanding themselves when a different query reaches them (e.g.,
/// `vp run build` produces a different query than the script's `vp run -r build`,
/// so the skip rule doesn't fire, but the prune rule catches root in the result).
/// Like the skip rule, extra args don't affect this — only the `TaskQuery` matters.
#[expect(clippy::too_many_lines, reason = "sequential planning steps are clearer in one function")]
pub async fn plan_query_request(
    query: Arc<TaskQuery>,
    plan_options: PlanOptions,
    mut context: PlanContext<'_, '_>,
) -> Result<crate::PlanResult, Error> {
    // Apply cache override from `--cache` / `--no-cache` flags on this request.
    //
    // When `None`, we skip the update so the context keeps whatever the parent
    // resolved — this is how `vp run --cache outer` propagates to a nested
    // `vp run inner` that has no flags of its own.
    let cache_override = plan_options.cache_override;
    if cache_override != CacheOverride::None {
        // Override is relative to the *workspace* config, not the parent's
        // resolved config. This means `vp run --no-cache outer` where outer
        // runs `vp run --cache inner` re-enables caching from the workspace
        // defaults, rather than from the parent's disabled state.
        let final_cache = resolve_cache_with_override(
            context.indexed_task_graph().global_cache_config().clone(),
            cache_override,
        );
        context.set_resolved_global_cache(final_cache);
    }
    // Resolve `context.resolved_remote_cache` for this level (see its doc for
    // the data flow). Write this level's `--remote-cache` flag to
    // `VP_REMOTE_CACHE` first, so it overrides inherited values and nested
    // levels inherit it. Leave the default unset so each level picks its own
    // from the endpoint it sees.
    if let Some(mode) = plan_options.remote_cache_mode {
        context.add_envs(std::iter::once((remote_cache::MODE_ENV, mode.as_str())));
    }
    let resolved_remote_cache =
        remote_cache::resolve(&context.resolved_global_cache().remote, context.envs())?;
    context.set_resolved_remote_cache(resolved_remote_cache);

    // Resolve `--bail` / `--no-bail` for this level the same way: write the
    // result to `VP_RUN_BAIL`, so nested levels inherit it, whether they're
    // expanded here or run by a `vp run` that a task spawns. The flag wins
    // over `VP_RUN_BAIL`, even an invalid one, which wins over `bail` in the
    // root config. Each level decides for itself: a level that bails may sit
    // inside one that doesn't, and the other way around.
    let env_bail = bail_from_env(context.envs());
    let inherited_bail =
        if plan_options.bail.is_some() { env_bail.ok().flatten() } else { env_bail? };
    let config_bail = context.indexed_task_graph().bail();
    let bail = plan_options.bail.or(inherited_bail).or(config_bail).unwrap_or(true);
    // Write it when it replaces an inherited value, including an invalid one,
    // and when it's `false` or overrides `bail: false` in the config, which a
    // nested level would otherwise fall back to.
    let replaces_env = inherited_bail != Some(bail)
        && context.envs().contains_key(EnvName::from_ref(OsStr::new(BAIL_ENV_NAME)));
    if replaces_env || !bail || config_bail == Some(false) {
        context.add_envs(std::iter::once((BAIL_ENV_NAME, if bail { "true" } else { "false" })));
    }

    // Resolve effective concurrency for this level.
    //
    // Priority (highest to lowest):
    // 1. `--concurrency-limit N` CLI flag
    // 2. `--parallel` (without the above) → unlimited
    // 3. `VP_RUN_CONCURRENCY_LIMIT` env var
    // 4. `DEFAULT_CONCURRENCY_LIMIT` (4)
    let effective_concurrency = match plan_options.concurrency_limit {
        Some(n) => n,
        None => {
            if plan_options.parallel {
                usize::MAX
            } else {
                concurrency_limit_from_env(context.envs())?
                    .unwrap_or(crate::DEFAULT_CONCURRENCY_LIMIT)
            }
        }
    };

    let parallel = plan_options.parallel;

    // Extra args are applied per-task below, not globally on the context.
    // Tasks explicitly requested by the query receive `extra_args`; tasks
    // only reached via `dependsOn` expansion receive an empty slice so that
    // caller-specific CLI args don't pollute dependency tasks.
    // See https://github.com/voidzero-dev/vite-task/issues/324.
    let extra_args = plan_options.extra_args;
    // Allocated once and shared across every dep-only task's context below,
    // instead of calling `Arc::new([])` inside the per-task loop.
    let empty_extra_args: Arc<[Str]> = Arc::from([]);
    context.set_parent_query(Arc::clone(&query));

    // Query matching tasks from the task graph.
    // An empty graph means either no packages matched the filter (caller
    // should succeed silently) or no selected package has the task (caller
    // should error or show the task selector). `selected_package_count`
    // tells the caller which case applies.
    let task_query_result = context.indexed_task_graph().query_tasks(&query).await?;

    // Strict mode (`--fail-if-no-match`): any user-provided `--filter` that
    // contributed zero packages is an error. Skip the per-filter warnings
    // below since the error already names every unmatched source.
    if plan_options.fail_if_no_match && !task_query_result.unmatched_selectors.is_empty() {
        return Err(Error::NoPackagesMatched { sources: task_query_result.unmatched_selectors });
    }

    #[expect(clippy::print_stderr, reason = "user-facing warning for typos in --filter")]
    for selector in &task_query_result.unmatched_selectors {
        eprintln!("No packages matched the filter: {selector}");
    }

    let no_packages_matched = task_query_result.selected_package_count == 0;
    let queried_tasks = task_query_result.execution_graph.tasks;

    // Prune rule: if the expanding task appears in the expansion, prune it.
    // This handles cases like root `"build": "vp run build"` — the root's build
    // task is in the result but expanding it would recurse, so we remove it and
    // reconnect its predecessors directly to its successors.
    let pruned_task: Option<TaskId> =
        context.expanding_task().filter(|id| queried_tasks.contains_key(id)).cloned();

    let mut execution_node_indices_by_task_id =
        FxHashMap::<&TaskId, ExecutionNodeIndex>::with_capacity_and_hasher(
            queried_tasks.len(),
            rustc_hash::FxBuildHasher,
        );

    // Build the inner DiGraph first, then validate acyclicity at the end.
    let mut inner_graph = InnerExecutionGraph::with_capacity(
        queried_tasks.len(),
        queried_tasks.values().map(|task| task.dependencies.len()).sum(),
    );

    // Plan each task as an execution node, skipping the pruned task
    for (task_id, task) in &queried_tasks {
        if Some(task_id) == pruned_task.as_ref() {
            continue;
        }
        let mut task_context = context.duplicate();
        // Only the explicitly requested tasks receive CLI extra args.
        // Dep-only tasks (pulled in via `dependsOn`) run with empty extras.
        if task.requested {
            task_context.set_extra_args(Arc::clone(&extra_args));
        } else {
            task_context.set_extra_args(Arc::clone(&empty_extra_args));
        }
        let task_execution =
            plan_task_as_execution_node(task.node, task_context, true).boxed_local().await?;
        execution_node_indices_by_task_id.insert(task_id, inner_graph.add_node(task_execution));
    }

    // Add edges between execution nodes according to task dependencies,
    // skipping edges involving the pruned task.
    for (from_task_id, task) in &queried_tasks {
        for to_task_id in &task.dependencies {
            if Some(from_task_id) == pruned_task.as_ref()
                || Some(to_task_id) == pruned_task.as_ref()
            {
                continue;
            }
            inner_graph.add_edge(
                execution_node_indices_by_task_id[from_task_id],
                execution_node_indices_by_task_id[to_task_id],
                (),
            );
        }
    }

    // Reconnect through the pruned node: wire each predecessor directly to each successor.
    if let Some(pruned) = &pruned_task {
        let preds: Vec<&TaskId> = queried_tasks
            .iter()
            .filter(|(_, task)| task.dependencies.contains(pruned))
            .map(|(task_id, _)| task_id)
            .collect();
        let succs = &queried_tasks[pruned].dependencies;
        for &pred in &preds {
            for succ in succs {
                if let (Some(&pe), Some(&se)) = (
                    execution_node_indices_by_task_id.get(pred),
                    execution_node_indices_by_task_id.get(succ),
                ) {
                    inner_graph.add_edge(pe, se, ());
                }
            }
        }
    }

    // If --parallel, discard all edges so tasks run independently.
    if parallel {
        inner_graph.clear_edges();
    }

    // Validate the graph is acyclic.
    // `try_from_graph` performs a DFS; if a cycle is found, it returns
    // `CycleError` containing the full cycle path as node indices.
    let graph = ExecutionGraph::try_from_graph(inner_graph, effective_concurrency, bail).map_err(
        |cycle| {
            // Map each execution node index in the cycle path to its human-readable TaskDisplay.
            // Every node in the cycle was added via `inner_graph.add_node()` above,
            // with a corresponding entry in `execution_node_indices_by_task_id`.
            let displays = cycle
                .cycle_path()
                .iter()
                .map(|&exec_idx| {
                    execution_node_indices_by_task_id
                        .iter()
                        .find_map(|(task_id, &mapped_exec_idx)| {
                            (mapped_exec_idx == exec_idx)
                                .then(|| queried_tasks[*task_id].node.task_display.clone())
                        })
                        .expect("cycle node must exist in execution_node_indices_by_task_id")
                })
                .collect();
            Error::CycleDependencyDetected(displays)
        },
    )?;

    Ok(crate::PlanResult { graph, no_packages_matched })
}

/// Parse `VP_RUN_CONCURRENCY_LIMIT` from the environment variables.
///
/// Returns `Ok(None)` if the variable is not set.
/// Returns `Err` if the variable is set but cannot be parsed as a positive integer.
fn concurrency_limit_from_env(
    envs: &FxHashMap<EnvName<Arc<OsStr>>, Arc<OsStr>>,
) -> Result<Option<usize>, Error> {
    let Some(value) = envs.get(EnvName::from_ref(OsStr::new("VP_RUN_CONCURRENCY_LIMIT"))) else {
        return Ok(None);
    };
    let s = value.to_str().ok_or_else(|| Error::InvalidConcurrencyLimitEnv(Arc::clone(value)))?;
    let n: usize = s.parse().map_err(|_| Error::InvalidConcurrencyLimitEnv(Arc::clone(value)))?;
    Ok(Some(n.max(1)))
}

/// `true` or `false`: whether a failed task cancels the run. Set by the user
/// or, for nested levels, by the level above. It reaches a `vp run` that a
/// task spawns as a separate process only if the task isn't cached: cached
/// tasks don't get `VP_*` variables by default.
const BAIL_ENV_NAME: &str = "VP_RUN_BAIL";

/// Parses `VP_RUN_BAIL` from the environment variables.
///
/// Returns `Ok(None)` if the variable is not set.
/// Returns `Err` if the variable is set to anything but `true` or `false`.
fn bail_from_env(envs: &FxHashMap<EnvName<Arc<OsStr>>, Arc<OsStr>>) -> Result<Option<bool>, Error> {
    let Some(value) = envs.get(EnvName::from_ref(OsStr::new(BAIL_ENV_NAME))) else {
        return Ok(None);
    };
    match value.to_str() {
        Some("true") => Ok(Some(true)),
        Some("false") => Ok(Some(false)),
        _ => Err(Error::InvalidBailEnv(Arc::clone(value))),
    }
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeSet;

    use rustc_hash::FxHashSet;
    use vt_graph::config::{
        CacheConfig, EnabledCacheConfig, EnvConfig, GlobResolver, ResolvedGlobConfig,
        user::{UserCacheConfig, UserInputEntry},
    };
    use vt_path::AbsolutePathBuf;
    use vt_str::Str;

    use super::{ParentCacheConfig, resolve_synthetic_cache_config};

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

    fn parent_config(includes_auto: bool, positive_globs: &[&str]) -> CacheConfig {
        CacheConfig {
            remote_cache_allowed: true,
            env_config: EnvConfig {
                fingerprinted_envs: FxHashSet::default(),
                untracked_env: FxHashSet::default(),
            },
            input_config: ResolvedGlobConfig {
                includes_auto,
                positive_globs: positive_globs.iter().map(|s| Str::from(*s)).collect(),
                negative_globs: BTreeSet::new(),
            },
            output_config: ResolvedGlobConfig {
                includes_auto: false,
                positive_globs: BTreeSet::new(),
                negative_globs: BTreeSet::new(),
            },
        }
    }

    fn globs(items: &[&str]) -> BTreeSet<Str> {
        items.iter().map(|s| Str::from(*s)).collect()
    }

    #[test]
    fn synthetic_input_none_preserves_parent() {
        let (pkg, ws) = test_paths();
        let parent = parent_config(true, &["src/**"]);
        let result = resolve_synthetic_cache_config(
            ParentCacheConfig::Inherited(parent),
            UserCacheConfig::with_config(EnabledCacheConfig {
                env: None,
                untracked_env: None,
                input: None,
                output: None,
                remote: None,
            }),
            &pkg,
            &ws,
            &GlobResolver::default(),
        )
        .unwrap()
        .unwrap();
        assert!(result.input_config.includes_auto);
        assert_eq!(result.input_config.positive_globs, globs(&["src/**"]));
        assert_eq!(result.input_config.negative_globs, globs(&[]));
    }

    #[test]
    fn synthetic_globs_merged_into_parent_default_auto() {
        let (pkg, ws) = test_paths();
        let parent = parent_config(true, &[]);
        let result = resolve_synthetic_cache_config(
            ParentCacheConfig::Inherited(parent),
            UserCacheConfig::with_config(EnabledCacheConfig {
                env: None,
                untracked_env: None,
                input: Some(vec![UserInputEntry::Glob("config/**".into())]),
                output: None,
                remote: None,
            }),
            &pkg,
            &ws,
            &GlobResolver::default(),
        )
        .unwrap()
        .unwrap();
        assert!(result.input_config.includes_auto);
        assert_eq!(result.input_config.positive_globs, globs(&["packages/my-pkg/config/**"]));
        assert_eq!(result.input_config.negative_globs, globs(&[]));
    }

    #[test]
    fn synthetic_globs_merged_into_parent_explicit_input() {
        let (pkg, ws) = test_paths();
        let parent = parent_config(false, &["src/**"]);
        let result = resolve_synthetic_cache_config(
            ParentCacheConfig::Inherited(parent),
            UserCacheConfig::with_config(EnabledCacheConfig {
                env: None,
                untracked_env: None,
                input: Some(vec![UserInputEntry::Glob("config/**".into())]),
                output: None,
                remote: None,
            }),
            &pkg,
            &ws,
            &GlobResolver::default(),
        )
        .unwrap()
        .unwrap();
        assert!(!result.input_config.includes_auto);
        assert_eq!(
            result.input_config.positive_globs,
            globs(&["packages/my-pkg/config/**", "src/**"])
        );
        assert_eq!(result.input_config.negative_globs, globs(&[]));
    }

    #[test]
    fn synthetic_auto_ignored_when_parent_has_explicit_input() {
        let (pkg, ws) = test_paths();
        let parent = parent_config(false, &["src/**"]);
        let result = resolve_synthetic_cache_config(
            ParentCacheConfig::Inherited(parent),
            UserCacheConfig::with_config(EnabledCacheConfig {
                env: None,
                untracked_env: None,
                input: Some(vec![
                    UserInputEntry::Glob("config/**".into()),
                    UserInputEntry::Auto(vt_graph::config::user::AutoTracking { auto: true }),
                ]),
                output: None,
                remote: None,
            }),
            &pkg,
            &ws,
            &GlobResolver::default(),
        )
        .unwrap()
        .unwrap();
        // User's explicit choice (no auto) takes precedence
        assert!(!result.input_config.includes_auto);
        assert_eq!(
            result.input_config.positive_globs,
            globs(&["packages/my-pkg/config/**", "src/**"])
        );
        assert_eq!(result.input_config.negative_globs, globs(&[]));
    }

    #[test]
    fn parent_auto_preserved_with_synthetic_globs() {
        let (pkg, ws) = test_paths();
        let parent = parent_config(true, &["tests/**"]);
        let result = resolve_synthetic_cache_config(
            ParentCacheConfig::Inherited(parent),
            UserCacheConfig::with_config(EnabledCacheConfig {
                env: None,
                untracked_env: None,
                input: Some(vec![UserInputEntry::Glob("config/**".into())]),
                output: None,
                remote: None,
            }),
            &pkg,
            &ws,
            &GlobResolver::default(),
        )
        .unwrap()
        .unwrap();
        assert!(result.input_config.includes_auto);
        assert_eq!(
            result.input_config.positive_globs,
            globs(&["packages/my-pkg/config/**", "tests/**"])
        );
        assert_eq!(result.input_config.negative_globs, globs(&[]));
    }

    #[test]
    fn parent_cache_disabled_ignores_synthetic_input() {
        let (pkg, ws) = test_paths();
        let result = resolve_synthetic_cache_config(
            ParentCacheConfig::Disabled,
            UserCacheConfig::with_config(EnabledCacheConfig {
                env: None,
                untracked_env: None,
                input: Some(vec![UserInputEntry::Glob("config/**".into())]),
                output: None,
                remote: None,
            }),
            &pkg,
            &ws,
            &GlobResolver::default(),
        )
        .unwrap();
        assert!(result.is_none());
    }

    #[test]
    fn synthetic_disables_cache_despite_parent() {
        let (pkg, ws) = test_paths();
        let parent = parent_config(true, &["src/**"]);
        let result = resolve_synthetic_cache_config(
            ParentCacheConfig::Inherited(parent),
            UserCacheConfig::disabled(),
            &pkg,
            &ws,
            &GlobResolver::default(),
        )
        .unwrap();
        assert!(result.is_none());
    }

    #[test]
    fn synthetic_disables_remote_cache_despite_parent() {
        let (pkg, ws) = test_paths();
        let parent = parent_config(true, &["src/**"]);
        let result = resolve_synthetic_cache_config(
            ParentCacheConfig::Inherited(parent),
            UserCacheConfig::with_config(EnabledCacheConfig {
                env: None,
                untracked_env: None,
                input: None,
                output: None,
                remote: Some(false),
            }),
            &pkg,
            &ws,
            &GlobResolver::default(),
        )
        .unwrap()
        .unwrap();
        assert!(!result.remote_cache_allowed);
    }

    #[test]
    fn synthetic_negative_globs_merged() {
        let (pkg, ws) = test_paths();
        let parent = parent_config(true, &["src/**"]);
        let result = resolve_synthetic_cache_config(
            ParentCacheConfig::Inherited(parent),
            UserCacheConfig::with_config(EnabledCacheConfig {
                env: None,
                untracked_env: None,
                input: Some(vec![UserInputEntry::Glob("!dist/**".into())]),
                output: None,
                remote: None,
            }),
            &pkg,
            &ws,
            &GlobResolver::default(),
        )
        .unwrap()
        .unwrap();
        assert_eq!(result.input_config.positive_globs, globs(&["src/**"]));
        assert_eq!(result.input_config.negative_globs, globs(&["packages/my-pkg/dist/**"]));
    }

    #[test]
    fn top_level_synthetic_includes_extra_untracked_env() {
        let (pkg, ws) = test_paths();
        let extra = [Str::from("VP_HOME"), Str::from("VP_VERSION")];
        let result = resolve_synthetic_cache_config(
            ParentCacheConfig::None { extra_untracked_env: &extra },
            UserCacheConfig::with_config(EnabledCacheConfig {
                env: None,
                untracked_env: Some(vec![Str::from("SYNTHETIC_VAR")]),
                input: None,
                output: None,
                remote: None,
            }),
            &pkg,
            &ws,
            &GlobResolver::default(),
        )
        .unwrap()
        .unwrap();
        assert!(result.env_config.untracked_env.contains("VP_HOME"));
        assert!(result.env_config.untracked_env.contains("VP_VERSION"));
        assert!(result.env_config.untracked_env.contains("SYNTHETIC_VAR"));
        assert!(!result.env_config.untracked_env.contains("VP_*"));
    }

    #[test]
    fn unfiltered_envs_pwd_follows_cwd_and_respects_prefix() {
        use std::{collections::BTreeMap, ffi::OsStr, sync::Arc};

        use rustc_hash::FxHashMap;
        use vt_casefold::EnvName;
        use vt_graph::config::ResolvedTaskOptions;
        use vt_path::AbsolutePath;

        use super::plan_spawn_execution;
        use crate::cache_metadata::ExecutionCacheKey;

        let (pkg, ws) = test_paths();
        let pkg: Arc<AbsolutePath> = pkg.into();
        let ws: Arc<AbsolutePath> = ws.into();
        let program: Arc<AbsolutePath> = ws.join("tool").into();
        let resolved_options = ResolvedTaskOptions {
            cwd: Arc::clone(&pkg),
            cache_config: Some(parent_config(true, &[])),
        };
        let pwd_key = EnvName::from_ref(OsStr::new("PWD"));

        // Inherited PWD is replaced with the task's cwd in unfiltered_envs.
        let inherited = Arc::new(FxHashMap::from_iter([(
            EnvName::new(Arc::<OsStr>::from(OsStr::new("PWD"))),
            Arc::<OsStr>::from(OsStr::new("/caller")),
        )]));
        let exec = plan_spawn_execution(
            &ws,
            Some(ExecutionCacheKey::ExecAPI(Arc::new([Str::from("k")]))),
            &BTreeMap::new(),
            &resolved_options,
            None,
            &inherited,
            Arc::clone(&program),
            Arc::new([]),
        )
        .unwrap();
        let meta = exec.cache_metadata.unwrap();
        assert_eq!(
            meta.unfiltered_envs.get(pwd_key).map(AsRef::as_ref),
            Some(pkg.as_path().as_os_str())
        );

        // Prefix assignment (`PWD=/custom cmd`) wins in unfiltered_envs too.
        let with_prefix = Arc::new(FxHashMap::from_iter([(
            EnvName::new(Arc::<OsStr>::from(OsStr::new("PWD"))),
            Arc::<OsStr>::from(OsStr::new("/custom")),
        )]));
        let prefix_envs = BTreeMap::from([(EnvName::new(Str::from("PWD")), Str::from("/custom"))]);
        let exec = plan_spawn_execution(
            &ws,
            Some(ExecutionCacheKey::ExecAPI(Arc::new([Str::from("k")]))),
            &prefix_envs,
            &resolved_options,
            None,
            &with_prefix,
            Arc::clone(&program),
            Arc::new([]),
        )
        .unwrap();
        let meta = exec.cache_metadata.unwrap();
        assert_eq!(
            meta.unfiltered_envs.get(pwd_key).map(AsRef::as_ref),
            Some(OsStr::new("/custom"))
        );

        // Absent PWD is not added to unfiltered_envs.
        let empty = Arc::new(FxHashMap::default());
        let exec = plan_spawn_execution(
            &ws,
            Some(ExecutionCacheKey::ExecAPI(Arc::new([Str::from("k")]))),
            &BTreeMap::new(),
            &resolved_options,
            None,
            &empty,
            program,
            Arc::new([]),
        )
        .unwrap();
        let meta = exec.cache_metadata.unwrap();
        assert!(!meta.unfiltered_envs.contains_key(pwd_key));
    }

    #[test]
    fn pwd_drops_trailing_separator_of_cwd() {
        use std::{collections::BTreeMap, ffi::OsStr, sync::Arc};

        use rustc_hash::FxHashMap;
        use vt_casefold::EnvName;
        use vt_graph::config::ResolvedTaskOptions;
        use vt_path::AbsolutePath;

        use super::plan_spawn_execution;

        let (pkg, ws) = test_paths();
        let ws: Arc<AbsolutePath> = ws.into();
        let program: Arc<AbsolutePath> = ws.join("tool").into();
        // The `PWD` that a task spawned in `cwd` sees when the caller's is `inherited`.
        let spawned_pwd = |cwd: &AbsolutePath, inherited: &OsStr| {
            let envs = Arc::new(FxHashMap::from_iter([(
                EnvName::new(Arc::<OsStr>::from(OsStr::new("PWD"))),
                Arc::<OsStr>::from(inherited),
            )]));
            let exec = plan_spawn_execution(
                &ws,
                None,
                &BTreeMap::new(),
                &ResolvedTaskOptions { cwd: cwd.into(), cache_config: None },
                None,
                &envs,
                Arc::clone(&program),
                Arc::new([]),
            )
            .unwrap();
            exec.spawn_command.spawn_envs.get(EnvName::from_ref(OsStr::new("PWD"))).cloned()
        };

        // A task of the package at the workspace root runs in the workspace
        // root joined with the package's empty relative path, which ends with
        // a separator.
        let root_package_cwd = ws.join("");
        assert_ne!(root_package_cwd.as_path().as_os_str(), ws.as_path().as_os_str());

        // An inherited `PWD` of another directory is replaced without the separator.
        assert_eq!(
            spawned_pwd(root_package_cwd.as_absolute_path(), OsStr::new("/caller")).as_deref(),
            Some(ws.as_path().as_os_str())
        );
        // An inherited `PWD` that differs from the cwd only by the trailing
        // separator names the same directory, so it is kept, either way round.
        assert_eq!(
            spawned_pwd(root_package_cwd.as_absolute_path(), ws.as_path().as_os_str()).as_deref(),
            Some(ws.as_path().as_os_str())
        );
        let pkg_with_separator = pkg.join("");
        assert_eq!(
            spawned_pwd(&pkg, pkg_with_separator.as_path().as_os_str()).as_deref(),
            Some(pkg_with_separator.as_path().as_os_str())
        );

        // A filesystem root keeps its separator.
        let fs_root =
            AbsolutePathBuf::new(if cfg!(windows) { "C:\\" } else { "/" }.into()).unwrap();
        assert_eq!(
            spawned_pwd(&fs_root, OsStr::new("/caller")).as_deref(),
            Some(fs_root.as_path().as_os_str())
        );
    }
}
