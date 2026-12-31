//! DAG scheduling for execution graphs: decides *which* leaf runs *when*
//! (dependency order, concurrency limits, fast-fail), and hands each leaf to
//! [`execute_spawn`] which owns *how* a single spawn runs.

use std::{
    cell::RefCell, ffi::OsStr, future, io::Write as _, num::NonZeroUsize, sync::Arc, time::Instant,
};

use futures_util::{FutureExt, StreamExt, future::LocalBoxFuture, stream::FuturesUnordered};
use petgraph::Direction;
use rustc_hash::FxHashMap;
use tokio::sync::Semaphore;
use tokio_util::sync::CancellationToken;
use vt_casefold::EnvName;
use vt_path::AbsolutePath;
use vt_plan::{
    ExecutionGraph, ExecutionItemDisplay, ExecutionItemKind, LeafExecutionKind,
    cache_metadata::CacheMetadata, execution_graph::ExecutionNodeIndex,
};

use super::{SpawnOutcome, cancel::CancelScope, execute_spawn, slot::TaskSlot};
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
/// on rayon's pool instead (see [`ExecutionCache::run_off_thread`]).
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
}

impl ExecutionContext<'_> {
    /// Execute all tasks in an execution graph concurrently, respecting dependencies.
    ///
    /// Uses a DAG scheduler: tasks whose dependencies have all completed are scheduled
    /// onto a `FuturesUnordered`, bounded by a per-graph `Semaphore` with
    /// `concurrency_limit` permits. Each recursive `Expanded` graph creates its own
    /// semaphore, so nested graphs have independent concurrency limits.
    ///
    /// Fast-fail: when a node fails, this acts on it through `scope`, which
    /// kills the in-flight child processes and stops the run, unless the
    /// graph doesn't `bail` (`--no-bail`). Once `scope` has
    /// stopped, by a failure or by Ctrl-C, this closes the semaphore, drains
    /// the remaining futures, and returns. A failed node doesn't release its
    /// dependents, so with `--no-bail` they never start, and every other
    /// node still runs.
    ///
    /// `path` is where `graph` is: empty for the root graph, and the path of
    /// the item it expands for a nested one.
    ///
    /// Returns whether any node in the graph failed.
    #[tracing::instrument(
        level = "debug",
        skip_all,
        fields(tasks = graph.graph.node_count(), concurrency_limit = graph.concurrency_limit)
    )]
    async fn execute_expanded_graph(
        &self,
        graph: &ExecutionGraph,
        path: &LeafPath,
        scope: &CancelScope,
    ) -> bool {
        if graph.graph.node_count() == 0 {
            return false;
        }

        let semaphore =
            Arc::new(Semaphore::new(graph.concurrency_limit.min(Semaphore::MAX_PERMITS)));

        let mut dep_count = count_dependencies(graph);

        let mut futures = FuturesUnordered::new();

        // Schedule initially ready nodes (no dependencies).
        for (&node_ix, &count) in &dep_count {
            if count == 0 {
                futures.push(self.spawn_node(graph, path, node_ix, &semaphore, scope));
            }
        }

        // Process completions and schedule newly ready dependents.
        // A failed node is acted on here, by the graph that owns it, not by
        // the leaf that failed, even once the scope has stopped: a task that
        // fails after Ctrl-C still kills the others. Once the scope has
        // stopped, close the semaphore (so pending acquires fail
        // immediately), schedule nothing more, and drain.
        let mut any_failed = false;
        while let Some((completed_ix, failed)) = futures.next().await {
            if failed {
                any_failed = true;
                scope.fail();
            }
            if scope.is_stopped() {
                semaphore.close();
                continue;
            }

            // A failed node doesn't release its dependents, so their counts
            // never reach zero.
            if failed {
                continue;
            }

            // Find dependents of the completed node (nodes that depend on it).
            // Edge X→completed means "X depends on completed", so X is a predecessor
            // in graph direction = neighbor in Incoming direction.
            for dependent in graph.graph.neighbors_directed(completed_ix, Direction::Incoming) {
                let count = dep_count.get_mut(&dependent).expect("all nodes are in dep_count");
                *count -= 1;
                if *count == 0 {
                    futures.push(self.spawn_node(graph, path, dependent, &semaphore, scope));
                }
            }
        }
        any_failed
    }

    /// Create a future that acquires a semaphore permit, then executes a graph node.
    ///
    /// The future resolves to the node and whether it failed; the caller acts
    /// on a failure. On semaphore closure or once `scope` has stopped, the node
    /// is skipped and doesn't count as failed.
    fn spawn_node<'a>(
        &'a self,
        graph: &'a ExecutionGraph,
        path: &'a LeafPath,
        node_ix: ExecutionNodeIndex,
        semaphore: &Arc<Semaphore>,
        scope: &'a CancelScope,
    ) -> LocalBoxFuture<'a, (ExecutionNodeIndex, bool)> {
        let sem = semaphore.clone();
        async move {
            let start = Instant::now();
            let failed = if let Some(mut slot) =
                TaskSlot::acquire(sem, graph.concurrency_limit).await
                && !scope.is_stopped()
            {
                tracing::debug!(
                    task = %graph.graph[node_ix].task_display,
                    waited = ?start.elapsed(),
                    "acquired a concurrency permit"
                );
                self.execute_node(graph, path, node_ix, &mut slot, scope).await
            } else {
                false
            };
            (node_ix, failed)
        }
        .boxed_local()
    }

    /// Execute a single node's items sequentially, returning whether one failed.
    ///
    /// A node may have multiple items (from `&&`-split commands). Items are executed
    /// in order; if any item fails, remaining items are skipped (preserving `&&`
    /// semantics). An `Expanded` item runs in a scope nested in `scope`, and
    /// fails if any node in its graph fails.
    async fn execute_node(
        &self,
        graph: &ExecutionGraph,
        path: &LeafPath,
        node_ix: ExecutionNodeIndex,
        slot: &mut TaskSlot,
        scope: &CancelScope,
    ) -> bool {
        let task_execution = &graph.graph[node_ix];

        for (item_index, item) in task_execution.items.iter().enumerate() {
            // A remote hit may have given the slot up.
            if !slot.reacquire().await || scope.is_stopped() {
                return false;
            }
            let item_path: Vec<_> = path.iter().copied().chain([(node_ix, item_index)]).collect();
            let failed = match &item.kind {
                ExecutionItemKind::Leaf(leaf_kind) => {
                    self.execute_leaf(
                        &item_path,
                        &item.execution_item_display,
                        leaf_kind,
                        slot,
                        scope,
                    )
                    .boxed_local()
                    .await
                }
                ExecutionItemKind::Expanded(nested_graph) => {
                    let nested_scope = scope.child(nested_graph.bail);
                    self.execute_expanded_graph(nested_graph, &item_path, &nested_scope)
                        .boxed_local()
                        .await
                }
            };
            if failed {
                return true;
            }
        }
        false
    }

    /// Execute a single leaf item (in-process command or spawned process).
    ///
    /// Creates a [`LeafExecutionReporter`](crate::session::reporter::LeafExecutionReporter)
    /// from the graph reporter and delegates to the appropriate execution
    /// method. Returns whether the leaf failed (non-zero exit or
    /// infrastructure error); the graph acts on it.
    ///
    /// A spawn gets its own kill token in `scope`: a failure still kills it,
    /// and when the spawn kills its own process (after failing to forward its
    /// output), other tasks keep running until the graph acts on the failure.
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
        slot: &mut TaskSlot,
        scope: &CancelScope,
    ) -> bool {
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
                    slot,
                    scope.spawn_kill_token(),
                    scope.stop_token(),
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
        failed
    }
}

/// The number of dependencies of each node.
fn count_dependencies(graph: &ExecutionGraph) -> FxHashMap<ExecutionNodeIndex, usize> {
    // Edge A→B means "A depends on B", so A's dependency count = outgoing edge count.
    graph
        .graph
        .node_indices()
        .map(|node_ix| (node_ix, graph.graph.neighbors(node_ix).count()))
        .collect()
}

/// Collect the tasks in `graph`, and in the graphs nested in it, that use the
/// remote cache, in about the order they run: first those without
/// dependencies, in the order [`ExecutionContext::execute_expanded_graph`]
/// starts them, and then the others, dependencies before their dependents.
fn collect_remote_cached<'a>(graph: &'a ExecutionGraph, tasks: &mut Vec<&'a CacheMetadata>) {
    let dep_count = count_dependencies(graph);
    let ready = dep_count.iter().filter(|(_, count)| **count == 0).map(|(node_ix, _)| *node_ix);
    let order = graph.graph.compute_topological_order();
    let waiting = order.into_iter().rev().filter(|node_ix| dep_count[node_ix] > 0);
    for item in ready.chain(waiting).flat_map(|node_ix| &graph.graph[node_ix].items) {
        match &item.kind {
            ExecutionItemKind::Expanded(nested_graph) => collect_remote_cached(nested_graph, tasks),
            ExecutionItemKind::Leaf(LeafExecutionKind::Spawn(spawn_execution)) => {
                let metadata = spawn_execution.cache_metadata.as_ref();
                tasks.extend(metadata.filter(|metadata| metadata.remote_cache.is_some()));
            }
            ExecutionItemKind::Leaf(LeafExecutionKind::InProcess(_)) => {}
        }
    }
}

impl Session<'_> {
    /// Execute an execution graph, reporting events through the provided reporter builder.
    ///
    /// The cache folder is created before the reporter is built, so an error creating it
    /// is reported directly to stderr without involving the reporter at all. The cache
    /// database is opened by the first task that uses it, and an error opening it fails
    /// that task.
    ///
    /// In a dry run (`RunKind::Dry`), each leaf only reports what a real run
    /// would do: nothing runs, and no cache entry is written.
    /// `file_check` says how many changed files a cache miss lists.
    ///
    /// `interrupt_token` is cancelled by Ctrl-C and nothing else. It stops the
    /// run (see [`CancelScope`]) without killing the running processes.
    ///
    /// In a real run, tasks' remote cache entries are fetched before the tasks
    /// are ready (see [`ExecutionCache::prefetch`]).
    ///
    /// Uploads to the remote cache run in the background and can outlive
    /// their tasks. Once the graph is done, this waits for them before the
    /// summary, telling the reporter how many are left. `interrupt_token`
    /// cancels them instead. Fast-fail doesn't, so tasks that succeeded
    /// before another one failed are still uploaded.
    ///
    /// Returns `Err(ExitStatus)` to indicate the caller should exit with the given status code.
    /// Returns `Ok(())` when all tasks succeeded.
    #[tracing::instrument(level = "debug", skip_all)]
    pub(crate) async fn execute_graph(
        &self,
        execution_graph: ExecutionGraph,
        builder: Box<dyn GraphExecutionReporterBuilder>,
        run_kind: RunKind,
        file_check: FileCheck,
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

        let reporter = RefCell::new(builder.build());

        let execution_context = ExecutionContext {
            reporter: &reporter,
            cache,
            workspace_root: &self.workspace_path,
            cache_dir: &self.cache_path,
            program_name: self.program_name.as_str(),
            run_kind,
            file_check,
        };

        // Execute the graph, fast-failing on a task failure at each level that
        // bails. Leaf-level errors are reported through the reporter,
        // which also decides the exit status, so whether a task failed isn't
        // needed here.
        let scope = CancelScope::root(&interrupt_token, execution_graph.bail);
        let mut remote_cached = Vec::new();
        if run_kind == RunKind::Real {
            collect_remote_cached(&execution_graph, &mut remote_cached);
        }
        let stop_token = scope.stop_token();
        // Fetches still in flight when the graph is done are dropped, so the
        // run doesn't wait for them.
        tokio::select! {
            biased;
            _ = execution_context.execute_expanded_graph(&execution_graph, &[], &scope) => {}
            () = async {
                cache.prefetch(remote_cached, &stop_token).await;
                future::pending::<()>().await;
            } => {}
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
        reporter.finish()
    }
}
