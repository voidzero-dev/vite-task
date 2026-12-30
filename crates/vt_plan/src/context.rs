use std::{env::JoinPathsError, ffi::OsStr, ops::Range, rc::Rc, sync::Arc};

use rustc_hash::FxHashMap;
use vt_casefold::EnvName;
use vt_graph::{
    IndexedTaskGraph, TaskId,
    config::{GlobResolver, ResolvedGlobalCacheConfig},
    query::TaskQuery,
};
use vt_path::AbsolutePath;
use vt_str::Str;

use crate::{
    PlanRequestParser, envs::EnvGlobSets, path_env::prepend_path_env,
    remote_cache::ResolvedRemoteCacheConfig,
};

#[derive(Debug, thiserror::Error)]
#[error(
    "Detected a recursion in task call stack: the last frame calls the {0}th frame", recursion_point + 1
)]
pub struct TaskRecursionError {
    /// The index in `task_call_stack` where the last frame recurses to.
    recursion_point: usize,
}

/// The context for planning an execution from a task.
///
/// `'a` borrows the session's state; `'l` is the task graph's config loader.
#[derive(Debug)]
pub struct PlanContext<'a, 'l> {
    /// The root path of the workspace.
    workspace_path: &'a Arc<AbsolutePath>,

    /// The current working directory.
    cwd: Arc<AbsolutePath>,

    /// The environment variables for the current execution context.
    ///
    /// `Arc`-shared with copy-on-write semantics: [`duplicate`](Self::duplicate)
    /// and downstream consumers (`ScriptCommand::envs`) share the map;
    /// mutations ([`add_envs`](Self::add_envs),
    /// [`prepend_path`](Self::prepend_path)) clone only when the map is
    /// currently shared.
    envs: Arc<FxHashMap<EnvName<Arc<OsStr>>, Arc<OsStr>>>,

    /// The callbacks for loading task graphs and parsing commands.
    callbacks: &'a mut (dyn PlanRequestParser + 'a),

    /// The current call stack of tasks being planned.
    task_call_stack: Vec<(TaskId, Range<usize>)>,

    /// The extra args (`vp run task [extra_arg...]`).
    /// It may come from real cli args, or commands in task scripts.
    extra_args: Arc<[Str]>,

    indexed_task_graph: &'a IndexedTaskGraph<'l>,

    /// The session's glob resolver, shared with task graph loading and every nested context.
    glob_resolver: Rc<GlobResolver>,

    /// Compiles env patterns once for all the commands planned.
    env_glob_sets: Rc<EnvGlobSets>,

    /// Final resolved global cache config, combining the graph's config with any CLI override.
    resolved_global_cache: ResolvedGlobalCacheConfig,

    /// Remote cache access for the commands planned at this `vp run` level.
    ///
    /// `plan_query_request` resolves it at the start of each level from
    /// `cache.remote` and the envs visible at that level, after writing the
    /// level's `--remote-cache` flag to `VP_REMOTE_CACHE`. Those envs include the
    /// process env, outer levels' flags, and prefixes on the command that
    /// started the level, like `VP_REMOTE_CACHE=off vp run build`. Prefixes on
    /// the level's own commands are added afterwards, so they reach the task
    /// processes but don't change this value.
    ///
    /// Settings pass between levels only through envs. A nested level gets a
    /// copy of this value through [`duplicate`](Self::duplicate), but replaces
    /// it before any reads.
    resolved_remote_cache: Option<ResolvedRemoteCacheConfig>,

    /// The query that caused the current expansion.
    /// Used by the skip rule to detect and skip duplicate nested expansions.
    parent_query: Arc<TaskQuery>,
}

impl<'a, 'l> PlanContext<'a, 'l> {
    #[expect(
        clippy::too_many_arguments,
        reason = "each argument initializes its own context field"
    )]
    pub fn new(
        workspace_path: &'a Arc<AbsolutePath>,
        cwd: Arc<AbsolutePath>,
        envs: Arc<FxHashMap<EnvName<Arc<OsStr>>, Arc<OsStr>>>,
        callbacks: &'a mut (dyn PlanRequestParser + 'a),
        indexed_task_graph: &'a IndexedTaskGraph<'l>,
        glob_resolver: Rc<GlobResolver>,
        resolved_global_cache: ResolvedGlobalCacheConfig,
        parent_query: Arc<TaskQuery>,
    ) -> Self {
        Self {
            workspace_path,
            cwd,
            envs,
            callbacks,
            task_call_stack: Vec::new(),
            indexed_task_graph,
            glob_resolver,
            env_glob_sets: Rc::default(),
            extra_args: Arc::default(),
            resolved_global_cache,
            resolved_remote_cache: None,
            parent_query,
        }
    }

    pub const fn envs(&self) -> &Arc<FxHashMap<EnvName<Arc<OsStr>>, Arc<OsStr>>> {
        &self.envs
    }

    /// Check if adding the given task would create a recursion in the call stack.
    pub fn check_recursion(&self, task_id: &TaskId) -> Result<(), TaskRecursionError> {
        if let Some(recursion_start) = self.task_call_stack.iter().position(|(id, _)| id == task_id)
        {
            return Err(TaskRecursionError { recursion_point: recursion_start });
        }
        Ok(())
    }

    pub const fn indexed_task_graph(&self) -> &'a IndexedTaskGraph<'l> {
        self.indexed_task_graph
    }

    pub const fn workspace_path(&self) -> &Arc<AbsolutePath> {
        self.workspace_path
    }

    pub fn glob_resolver(&self) -> &GlobResolver {
        &self.glob_resolver
    }

    pub fn env_glob_sets(&self) -> &EnvGlobSets {
        &self.env_glob_sets
    }

    /// Push a new frame onto the task call stack.
    pub fn push_stack_frame(&mut self, task_id: TaskId, command_span: Range<usize>) {
        self.task_call_stack.push((task_id, command_span));
    }

    pub fn callbacks(&mut self) -> &mut (dyn PlanRequestParser + '_) {
        self.callbacks
    }

    pub fn prepend_path(&mut self, path_to_prepend: &AbsolutePath) -> Result<(), JoinPathsError> {
        prepend_path_env(Arc::make_mut(&mut self.envs), path_to_prepend)
    }

    pub fn add_envs(
        &mut self,
        new_envs: impl Iterator<Item = (impl AsRef<OsStr>, impl AsRef<OsStr>)>,
    ) {
        // Don't touch the Arc for an empty iterator — `make_mut` would clone
        // the shared map for nothing (most commands have no prefix envs).
        let mut new_envs = new_envs.peekable();
        if new_envs.peek().is_none() {
            return;
        }
        let envs = Arc::make_mut(&mut self.envs);
        for (key, value) in new_envs {
            envs.insert(EnvName::new(Arc::from(key.as_ref())), Arc::from(value.as_ref()));
        }
    }

    pub const fn extra_args(&self) -> &Arc<[Str]> {
        &self.extra_args
    }

    pub fn set_extra_args(&mut self, extra_args: Arc<[Str]>) {
        self.extra_args = extra_args;
    }

    pub const fn resolved_global_cache(&self) -> &ResolvedGlobalCacheConfig {
        &self.resolved_global_cache
    }

    pub fn set_resolved_global_cache(&mut self, config: ResolvedGlobalCacheConfig) {
        self.resolved_global_cache = config;
    }

    pub const fn resolved_remote_cache(&self) -> Option<&ResolvedRemoteCacheConfig> {
        self.resolved_remote_cache.as_ref()
    }

    pub fn set_resolved_remote_cache(&mut self, config: Option<ResolvedRemoteCacheConfig>) {
        self.resolved_remote_cache = config;
    }

    pub fn parent_query(&self) -> &TaskQuery {
        &self.parent_query
    }

    pub fn set_parent_query(&mut self, query: Arc<TaskQuery>) {
        self.parent_query = query;
    }

    /// Returns the task currently being expanded (whose command triggered a nested query).
    /// This is the last task on the call stack, or `None` at the top level.
    pub fn expanding_task(&self) -> Option<&TaskId> {
        self.task_call_stack.last().map(|(id, _)| id)
    }

    pub fn duplicate(&mut self) -> PlanContext<'_, 'l> {
        PlanContext {
            workspace_path: self.workspace_path,
            cwd: Arc::clone(&self.cwd),
            envs: Arc::clone(&self.envs),
            callbacks: self.callbacks,
            task_call_stack: self.task_call_stack.clone(),
            indexed_task_graph: self.indexed_task_graph,
            glob_resolver: Rc::clone(&self.glob_resolver),
            env_glob_sets: Rc::clone(&self.env_glob_sets),
            extra_args: Arc::clone(&self.extra_args),
            resolved_global_cache: self.resolved_global_cache.clone(),
            resolved_remote_cache: self.resolved_remote_cache.clone(),
            parent_query: Arc::clone(&self.parent_query),
        }
    }
}
