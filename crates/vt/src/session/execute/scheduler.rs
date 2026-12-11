//! DAG scheduling for execution graphs: decides *which* leaf runs *when*
//! (dependency order, concurrency limits, fast-fail), and hands each leaf to
//! [`execute_spawn`] which owns *how* a single spawn runs.

use std::{cell::RefCell, ffi::OsStr, io::Write as _, num::NonZeroUsize, sync::Arc, time::Instant};

use futures_util::{FutureExt, StreamExt, future::LocalBoxFuture, stream::FuturesUnordered};
use petgraph::Direction;
use rustc_hash::FxHashMap;
use tokio::sync::Semaphore;
use tokio_util::sync::CancellationToken;
use vt_casefold::EnvName;
use vt_path::AbsolutePath;
use vt_plan::{
    ExecutionGraph, ExecutionItemDisplay, ExecutionItemKind, LeafExecutionKind,
    execution_graph::ExecutionNodeIndex,
};

use super::{SpawnOutcome, execute_spawn};
use crate::{
    Session,
    session::{
        cache::{ExecutionCache, FileCheck},
        event::{CacheDisabledReason, CacheStatus, LeafOutcome, RunKind},
        reporter::{ExitStatus, GraphExecutionReporter, GraphExecutionReporterBuilder, LeafPath},
    },
};

/// If set, the reporter isn't told about the uploads still running when the
/// graph is done, so there is no message about them, but the `uploads-pending`
/// milestone is still emitted. Whether an upload is still running then depends
/// on how fast the remote cache responds, so tests set this to keep their
/// output stable.
const HIDE_PENDING_UPLOADS_ENV: &str = "VP_RUN_INTERNAL_HIDE_PENDING_UPLOADS";

/// Holds shared references needed during graph execution.
///
/// The `reporter` field is wrapped in `RefCell` because concurrent futures
/// (via `FuturesUnordered`) need shared access to create leaf reporters.
/// Since all futures run on a single thread (no `tokio::spawn`), `RefCell`
/// is sufficient for interior mutability. That thread also runs any blocking
/// work done inside them, so a cache lookup hashes inputs and checks entries
/// on rayon's pool instead (see
/// [`run_off_thread`](crate::session::cache::run_off_thread)).
///
/// Cache fields are passed through to [`execute_spawn`] for cache-aware execution.
struct ExecutionContext<'a> {
    /// The graph-level reporter, used to create leaf reporters via `new_leaf_execution()`.
    /// Wrapped in `RefCell` for shared access from concurrent task futures.
    reporter: &'a RefCell<Box<dyn GraphExecutionReporter>>,
    /// The execution cache for looking up and storing cached results.
    cache: &'a ExecutionCache,
    /// Workspace root that relative paths in cache entries (inputs, outputs,
    /// archives) are resolved against.
    workspace_root: &'a Arc<AbsolutePath>,
    /// Directory where cache files (db, archives) are stored.
    cache_dir: &'a AbsolutePath,
    /// Public-facing program name (e.g. `vp`), used in user-facing error
    /// messages that suggest a CLI command (e.g. `cache clean`).
    program_name: &'a str,
    /// In a dry run, each leaf is looked up and reported as in a real run, but
    /// nothing runs: see [`execute_spawn`].
    run_kind: RunKind,
    /// How many changed files a cache miss lists.
    file_check: FileCheck,
    /// Token cancelled when a task fails. Kills in-flight child processes
    /// (via `start_kill` in spawn.rs).
    fast_fail_token: CancellationToken,
    /// Token cancelled by Ctrl-C, and by fast-fail as a child of
    /// `fast_fail_token`. Prevents scheduling new tasks and caching results,
    /// and stops remote cache lookups. On Ctrl-C, running processes are
    /// left to handle SIGINT naturally.
    cancel_token: CancellationToken,
}

impl ExecutionContext<'_> {
    /// Returns true if execution has been cancelled, either by a task
    /// failure (fast-fail) or by Ctrl-C (interrupt).
    fn cancelled(&self) -> bool {
        self.cancel_token.is_cancelled()
    }

    /// Execute all tasks in an execution graph concurrently, respecting dependencies.
    ///
    /// Uses a DAG scheduler: tasks whose dependencies have all completed are scheduled
    /// onto a `FuturesUnordered`, bounded by a per-graph `Semaphore` with
    /// `concurrency_limit` permits. Each recursive `Expanded` graph creates its own
    /// semaphore, so nested graphs have independent concurrency limits.
    ///
    /// Fast-fail: if any task fails, `execute_leaf` cancels the `fast_fail_token`
    /// (killing in-flight child processes). Ctrl-C cancels the `cancel_token`.
    /// Either cancellation causes this method to close the semaphore, drain
    /// remaining futures, and return.
    ///
    /// `path` is where `graph` is: empty for the root graph, and the path of
    /// the item it expands for a nested one.
    #[tracing::instrument(
        level = "debug",
        skip_all,
        fields(tasks = graph.graph.node_count(), concurrency_limit = graph.concurrency_limit)
    )]
    async fn execute_expanded_graph(&self, graph: &ExecutionGraph, path: &LeafPath) {
        if graph.graph.node_count() == 0 {
            return;
        }

        let semaphore =
            Arc::new(Semaphore::new(graph.concurrency_limit.min(Semaphore::MAX_PERMITS)));

        // Compute dependency count for each node.
        // Edge A→B means "A depends on B", so A's dependency count = outgoing edge count.
        let mut dep_count: FxHashMap<ExecutionNodeIndex, usize> = FxHashMap::default();
        for node_ix in graph.graph.node_indices() {
            dep_count.insert(node_ix, graph.graph.neighbors(node_ix).count());
        }

        let mut futures = FuturesUnordered::new();

        // Schedule initially ready nodes (no dependencies).
        for (&node_ix, &count) in &dep_count {
            if count == 0 {
                futures.push(self.spawn_node(graph, path, node_ix, &semaphore));
            }
        }

        // Process completions and schedule newly ready dependents.
        // On failure, `execute_leaf` cancels the token — we detect it here, close
        // the semaphore (so pending acquires fail immediately), and drain.
        while let Some(completed_ix) = futures.next().await {
            if self.cancelled() {
                semaphore.close();
                while futures.next().await.is_some() {}
                return;
            }

            // Find dependents of the completed node (nodes that depend on it).
            // Edge X→completed means "X depends on completed", so X is a predecessor
            // in graph direction = neighbor in Incoming direction.
            for dependent in graph.graph.neighbors_directed(completed_ix, Direction::Incoming) {
                let count = dep_count.get_mut(&dependent).expect("all nodes are in dep_count");
                *count -= 1;
                if *count == 0 {
                    futures.push(self.spawn_node(graph, path, dependent, &semaphore));
                }
            }
        }
    }

    /// Create a future that acquires a semaphore permit, then executes a graph node.
    ///
    /// On failure, `execute_node` cancels the `fast_fail_token` — the caller
    /// detects this after the future completes. On semaphore closure or prior
    /// cancellation, the node is skipped.
    fn spawn_node<'a>(
        &'a self,
        graph: &'a ExecutionGraph,
        path: &'a LeafPath,
        node_ix: ExecutionNodeIndex,
        semaphore: &Arc<Semaphore>,
    ) -> LocalBoxFuture<'a, ExecutionNodeIndex> {
        let sem = semaphore.clone();
        async move {
            let start = Instant::now();
            if let Ok(_permit) = sem.acquire_owned().await
                && !self.cancelled()
            {
                tracing::debug!(
                    task = %graph.graph[node_ix].task_display,
                    waited = ?start.elapsed(),
                    "acquired a concurrency permit"
                );
                self.execute_node(graph, path, node_ix).await;
            }
            node_ix
        }
        .boxed_local()
    }

    /// Execute a single node's items sequentially.
    ///
    /// A node may have multiple items (from `&&`-split commands). Items are executed
    /// in order; if any item fails, `execute_leaf` cancels the `fast_fail_token`
    /// and remaining items are skipped (preserving `&&` semantics).
    async fn execute_node(
        &self,
        graph: &ExecutionGraph,
        path: &LeafPath,
        node_ix: ExecutionNodeIndex,
    ) {
        let task_execution = &graph.graph[node_ix];

        for (item_index, item) in task_execution.items.iter().enumerate() {
            if self.cancelled() {
                return;
            }
            let item_path: Vec<_> = path.iter().copied().chain([(node_ix, item_index)]).collect();
            match &item.kind {
                ExecutionItemKind::Leaf(leaf_kind) => {
                    self.execute_leaf(&item_path, &item.execution_item_display, leaf_kind)
                        .boxed_local()
                        .await;
                }
                ExecutionItemKind::Expanded(nested_graph) => {
                    self.execute_expanded_graph(nested_graph, &item_path).boxed_local().await;
                }
            }
        }
    }

    /// Execute a single leaf item (in-process command or spawned process).
    ///
    /// Creates a [`LeafExecutionReporter`](crate::session::reporter::LeafExecutionReporter)
    /// from the graph reporter and delegates to the appropriate execution
    /// method. On failure (non-zero exit or infrastructure error), cancels the
    /// `fast_fail_token`.
    #[tracing::instrument(
        level = "debug",
        skip_all,
        fields(task = %item_display.task_display, command = %item_display.command)
    )]
    async fn execute_leaf(
        &self,
        path: &LeafPath,
        item_display: &ExecutionItemDisplay,
        leaf_kind: &LeafExecutionKind,
    ) {
        let start = Instant::now();
        // Borrow the reporter briefly to create the leaf reporter, then drop
        // the RefCell guard before any `.await` point.
        let mut leaf_reporter =
            self.reporter.borrow_mut().new_leaf_execution(path, item_display, leaf_kind);

        let failed = match leaf_kind {
            LeafExecutionKind::InProcess(in_process_execution) => {
                // In-process (built-in) commands: caching is disabled, execute synchronously
                let mut stdio_config = leaf_reporter
                    .start(&CacheStatus::Disabled(CacheDisabledReason::InProcessExecution));

                // A dry run doesn't run it.
                if self.run_kind == RunKind::Real {
                    let execution_output = in_process_execution.execute();
                    // Write output to the stdout writer from StdioConfig
                    let _ = stdio_config.writers.stdout_writer.write_all(&execution_output.stdout);
                    let _ = stdio_config.writers.stdout_writer.flush();
                }

                leaf_reporter.finish(LeafOutcome::InProcess);
                false
            }
            LeafExecutionKind::Spawn(spawn_execution) => {
                let outcome = execute_spawn(
                    leaf_reporter,
                    spawn_execution,
                    self.cache,
                    self.workspace_root,
                    self.cache_dir,
                    self.program_name,
                    self.run_kind,
                    self.file_check,
                    self.fast_fail_token.clone(),
                    self.cancel_token.clone(),
                )
                .await;
                match outcome {
                    SpawnOutcome::CacheHit
                    | SpawnOutcome::WouldSpawn
                    | SpawnOutcome::SpawnedSuccess
                    | SpawnOutcome::Cancelled => false,
                    SpawnOutcome::SpawnedFailed(_) | SpawnOutcome::InfraError => true,
                }
            }
        };
        tracing::debug!(failed, elapsed = ?start.elapsed(), "finished the task item");
        if failed {
            self.fast_fail_token.cancel();
        }
    }
}

impl Session<'_> {
    /// Execute an execution graph, reporting events through the provided reporter builder.
    ///
    /// Cache is initialized only if any leaf execution needs it. The reporter is built
    /// after cache initialization, so cache errors are reported directly to stderr
    /// without involving the reporter at all.
    ///
    /// In a dry run (`RunKind::Dry`), each leaf only reports what a real run
    /// would do: nothing runs, and no cache entry is written.
    /// `file_check` says how many changed files a cache miss lists.
    ///
    /// `fast_fail_token` and `cancel_token` are described on [`ExecutionContext`].
    ///
    /// Uploads to the remote cache run in the background and can outlive
    /// their tasks. Once the graph is done, this waits for them before the
    /// summary, telling the reporter how many are left. `interrupt_token`,
    /// which only Ctrl-C cancels, cancels them instead. Fast-fail doesn't, so
    /// tasks that succeeded before another one failed are still uploaded.
    ///
    /// Returns `Err(ExitStatus)` to indicate the caller should exit with the given status code.
    /// Returns `Ok(())` when all tasks succeeded.
    #[tracing::instrument(level = "debug", skip_all)]
    #[expect(clippy::too_many_arguments, reason = "each argument sets how the graph is executed")]
    pub(crate) async fn execute_graph(
        &self,
        execution_graph: ExecutionGraph,
        builder: Box<dyn GraphExecutionReporterBuilder>,
        run_kind: RunKind,
        file_check: FileCheck,
        fast_fail_token: CancellationToken,
        cancel_token: CancellationToken,
        interrupt_token: CancellationToken,
    ) -> Result<(), ExitStatus> {
        // Initialize cache before building the reporter. Cache errors are reported
        // directly to stderr and cause an early exit, keeping the reporter flow clean
        // (the reporter's `finish()` no longer accepts graph-level error messages).
        let cache = match self.cache() {
            Ok(cache) => cache,
            #[expect(clippy::print_stderr, reason = "cache init errors bypass the reporter")]
            Err(err) => {
                eprintln!("Failed to initialize cache: {err}");
                return Err(ExitStatus::FAILURE);
            }
        };

        // The workspace's config names branches and trust settings. A plan
        // comes from the task graph, so it's loaded by now.
        if let Some(task_graph) = self.loaded_task_graph() {
            cache.configure_sharing(&task_graph.global_cache_config().sharing);
        }

        let reporter = RefCell::new(builder.build());

        let execution_context = ExecutionContext {
            reporter: &reporter,
            cache,
            workspace_root: &self.workspace_path,
            cache_dir: cache.dir(),
            program_name: self.program_name.as_str(),
            run_kind,
            file_check,
            fast_fail_token,
            cancel_token,
        };

        // Execute the graph with fast-fail: if any task fails, remaining tasks
        // are skipped. Leaf-level errors are reported through the reporter.
        execution_context.execute_expanded_graph(&execution_graph, &[]).await;

        // A real run that wasn't interrupted leaves its manifests to upload
        // and tidies the store.
        if run_kind == RunKind::Real && !interrupt_token.is_cancelled() {
            cache.finish_run(&interrupt_token).await;
        }

        // Nested graphs share the cache, so this waits for their uploads too.
        // After Ctrl-C, the uploads are cancelled without a message.
        let mut reporter = reporter.into_inner();
        let hide_pending_uploads =
            self.envs.contains_key(EnvName::from_ref(OsStr::new(HIDE_PENDING_UPLOADS_ENV)));
        if !interrupt_token.is_cancelled()
            && let Some(pending) = NonZeroUsize::new(cache.pending_uploads())
        {
            if !hide_pending_uploads {
                reporter.uploads_pending(pending);
            }
            vt_pty_terminal_test_client::mark_milestone("uploads-pending");
        }
        cache.wait_for_uploads(&interrupt_token).await;

        // Leaf-level errors, non-zero exit statuses, and failed uploads are
        // tracked internally by the reporter.
        let result = reporter.finish();
        if !interrupt_token.is_cancelled() {
            // Last, below the summary, where a CI log ends.
            self.warn_about_an_old_remote_server(cache);
        }
        self.save_last_summary(cache);
        result
    }
}
