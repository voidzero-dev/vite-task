//! Task query: map a `PackageQuery` to a `TaskExecutionGraph`.
//!
//! # Two-stage model
//!
//! Stage 1 — package selection — is handled by `IndexedPackageGraph::resolve_query`
//! and produces a `DiGraphMap<PackageNodeIndex, ()>` (the *package subgraph*).
//!
//! Stage 2 — task mapping — is handled by `map_subgraph_to_tasks`:
//! - Packages that **have** the requested task are mapped to that task.
//! - Packages that **lack** the task are *skipped*: a task depends on another when a
//!   path leads from its package to the other's through task-lacking packages only.
//!   This preserves transitive ordering even when intermediate packages miss the task.
//!
//! Explicit `dependsOn` dependencies are then added on top by `add_dependencies`.

use std::collections::{BTreeMap, BTreeSet};

use fixedbitset::FixedBitSet;
use petgraph::{algo::kosaraju_scc, prelude::DiGraphMap, visit::NodeFiltered};
use rustc_hash::FxHashMap;
use vt_str::Str;
use vt_workspace::PackageNodeIndex;
pub use vt_workspace::package_graph::{PackageQuery, PackageQueryResolveError};

use crate::{IndexedTaskGraph, TaskGraphLoadError, TaskId, TaskNode};

/// A task execution graph queried from a `TaskQuery`.
///
/// `tasks` maps each selected task's ID to the task and the IDs of the tasks
/// it runs after.
///
/// A task is `requested` when the user typed it on the CLI — i.e. it was
/// added by `map_subgraph_to_tasks` (stage 2), not reached only via
/// `dependsOn` expansion in `IndexedTaskGraph::add_dependencies` (stage 3).
///
/// For example, given `test` with `dependsOn: ["build"]` and the command
/// `vp run test some-filter`:
///
/// - `tasks` contains both `test` and `build`, and `test` depends on `build`.
/// - Only `test` is `requested`.
///
/// The planner uses this distinction to forward `some-filter` to `test`
/// while running `build` with no extra args.
#[derive(Debug, Default, Clone)]
pub struct TaskExecutionGraph<'g> {
    pub tasks: BTreeMap<TaskId, QueriedTask<'g>>,
}

/// A task selected by a [`TaskQuery`].
#[derive(Debug, Clone)]
pub struct QueriedTask<'g> {
    pub node: &'g TaskNode,

    /// The tasks this one runs after, all of which are in the same [`TaskExecutionGraph`].
    pub dependencies: BTreeSet<TaskId>,

    /// Whether the query selected this task itself, rather than through `dependsOn`.
    pub requested: bool,
}

/// A query for which tasks to run.
///
/// A `TaskQuery` must be **self-contained**: it fully describes which tasks
/// will be selected, without relying on ambient state such as cwd or
/// environment variables. For example, the implicit cwd is captured as a
/// `ContainingPackage(path)` selector inside [`PackageQuery`], so two
/// queries from different directories compare as unequal even though the
/// user typed the same CLI arguments.
///
/// This property is essential for the **skip rule** in task planning, which
/// compares the nested query against the parent query with `==`. If any
/// external context leaked into the comparison (or was excluded from it),
/// the skip rule would either miss legitimate recursion or incorrectly
/// suppress distinct expansions.
#[derive(Debug, PartialEq)]
pub struct TaskQuery {
    /// Which packages to select.
    pub package_query: PackageQuery,

    /// The task name to run within each selected package.
    pub task_name: Str,

    /// Whether to include explicit `dependsOn` dependencies from the task config.
    pub include_explicit_deps: bool,
}

/// The result of [`IndexedTaskGraph::query_tasks`].
#[derive(Debug)]
pub struct TaskQueryResult<'g> {
    /// The final execution graph for the selected tasks.
    ///
    /// May be empty if no selected packages have the requested task, or if no
    /// packages matched the filters. The caller distinguishes the two cases
    /// with [`Self::selected_package_count`].
    pub execution_graph: TaskExecutionGraph<'g>,

    /// Original `--filter` strings for inclusion filters that contributed no
    /// packages to the final selected set — either the core selector matched
    /// nothing, or the traversal (e.g. `^...`) collapsed an otherwise-matching
    /// seed down to zero.
    ///
    /// Omits synthetic filters (implicit cwd, `-w`) since the user didn't type them.
    /// Always empty when `PackageQuery::All` was used.
    pub unmatched_selectors: Vec<Str>,

    /// Number of packages in the resolved package subgraph (Stage 1 result),
    /// before any task mapping.
    ///
    /// `0` means the filter expression(s) selected no packages at all — this
    /// is what tells the caller "no packages matched the filter" rather than
    /// "packages were selected but none have the requested task".
    pub selected_package_count: usize,
}

/// Errors that can occur when querying the task graph.
#[derive(Debug, thiserror::Error)]
pub enum TaskQueryError {
    #[error(transparent)]
    PackageQueryResolve(#[from] PackageQueryResolveError),

    #[error(transparent)]
    TaskGraphLoad(#[from] TaskGraphLoadError),
}

impl IndexedTaskGraph<'_> {
    /// Query the task graph based on the given [`TaskQuery`].
    ///
    /// Returns a [`TaskQueryResult`] containing the execution graph and any
    /// unmatched selectors. The execution graph may be empty — the caller decides
    /// what to do in that case (show task selector, emit warnings, etc.).
    ///
    /// # Errors
    ///
    /// Returns [`PackageQueryResolveError`] when an exact package name (from a
    /// `pkg#task` specifier) matches no package or several, and
    /// [`TaskGraphLoadError`] when the tasks of a selected package fail to load.
    ///
    /// # Order of operations
    ///
    /// 1. Resolve `PackageQuery` → package subgraph (Stage 1).
    /// 2. Map package subgraph → task execution graph, skipping task-lacking
    ///    packages (Stage 2).
    /// 3. Expand explicit `dependsOn` edges (if `include_explicit_deps`).
    pub async fn query_tasks(
        &self,
        query: &TaskQuery,
    ) -> Result<TaskQueryResult<'_>, TaskQueryError> {
        let mut execution_graph = TaskExecutionGraph::default();

        // Stage 1: resolve package selection.
        let resolution = self.package_graph().resolve_query(&query.package_query)?;
        let selected_package_count = resolution.package_subgraph.node_count();

        // Stage 2: map each selected package to its task node.
        self.map_subgraph_to_tasks(
            &resolution.package_subgraph,
            &query.task_name,
            &mut execution_graph,
        )
        .await?;

        // Expand explicit dependsOn edges (may add new task nodes from outside the subgraph).
        if query.include_explicit_deps {
            self.add_dependencies(&mut execution_graph).await?;
        }

        Ok(TaskQueryResult {
            execution_graph,
            unmatched_selectors: resolution.unmatched_selectors,
            selected_package_count,
        })
    }

    /// Map a package subgraph to a task execution graph.
    ///
    /// For packages **with** the task: add the task, depending on the tasks that
    /// [`find_dependencies`] finds for its package.
    async fn map_subgraph_to_tasks<'g>(
        &'g self,
        package_subgraph: &DiGraphMap<PackageNodeIndex, ()>,
        task_name: &Str,
        execution_graph: &mut TaskExecutionGraph<'g>,
    ) -> Result<(), TaskGraphLoadError> {
        // All packages that have the requested task, and their tasks in the same order.
        let mut packages = Vec::<PackageNodeIndex>::new();
        let mut tasks = Vec::<&'g TaskNode>::new();
        for package_index in package_subgraph.nodes() {
            let id = TaskId { package_index, task_name: task_name.clone() };
            if let Some(task) = self.task(&id).await? {
                packages.push(package_index);
                tasks.push(task);
            }
        }

        // All tasks added here are explicitly requested.
        for (&task, dependencies) in
            tasks.iter().zip(find_dependencies(package_subgraph, &packages))
        {
            let dependencies = dependencies.ones().map(|index| tasks[index].id.clone()).collect();
            execution_graph
                .tasks
                .insert(task.id.clone(), QueriedTask { node: task, dependencies, requested: true });
        }
        Ok(())
    }

    /// Recursively add `dependsOn` dependencies to the execution graph.
    ///
    /// Starts from the tasks in `execution_graph` and follows their `dependsOn`,
    /// adding new tasks to the frontier until no new tasks are discovered.
    async fn add_dependencies<'g>(
        &'g self,
        execution_graph: &mut TaskExecutionGraph<'g>,
    ) -> Result<(), TaskGraphLoadError> {
        let mut frontier: Vec<TaskId> = execution_graph.tasks.keys().cloned().collect();

        // Continue until no new tasks are added to the frontier.
        //
        // Tasks added here are dependency-only tasks and must NOT be marked as
        // `requested` — the planner uses that distinction to decide whether to
        // forward CLI extra args to a task.
        while !frontier.is_empty() {
            let mut next_frontier = Vec::new();

            for from in frontier {
                for dependency in self.depends_on(&from).await? {
                    if !execution_graph.tasks.contains_key(&dependency.id) {
                        execution_graph.tasks.insert(
                            dependency.id.clone(),
                            QueriedTask {
                                node: dependency,
                                dependencies: BTreeSet::new(),
                                requested: false,
                            },
                        );
                        next_frontier.push(dependency.id.clone());
                    }
                    execution_graph
                        .tasks
                        .get_mut(&from)
                        .expect("frontier tasks are in the execution graph")
                        .dependencies
                        .insert(dependency.id.clone());
                }
            }

            frontier = next_frontier;
        }
        Ok(())
    }
}

/// For each of `packages`, which are the nodes of `package_subgraph` that have the
/// task, find the ones that a path leads to through task-lacking packages only.
/// Each result is a set of indices into `packages`.
///
/// Packages with the task often share the task-lacking ones behind them, so what those
/// lead to is computed once per package, dependencies first, rather than once per path
/// or per package with the task. Task-lacking packages on a cycle all lead to the same
/// packages, so each strongly connected component of them shares one set.
fn find_dependencies(
    package_subgraph: &DiGraphMap<PackageNodeIndex, ()>,
    packages: &[PackageNodeIndex],
) -> impl Iterator<Item = FixedBitSet> {
    let index_by_package: FxHashMap<PackageNodeIndex, usize> =
        packages.iter().enumerate().map(|(index, &package)| (package, index)).collect();

    let mut lacking_components = Vec::<FixedBitSet>::new();
    let mut component_by_lacking = FxHashMap::<PackageNodeIndex, usize>::default();

    let lacking =
        NodeFiltered::from_fn(package_subgraph, |package| !index_by_package.contains_key(&package));
    // `kosaraju_scc` returns a component after all the components it leads to.
    // Unlike `tarjan_scc`, it doesn't recurse, so a long chain can't overflow the stack.
    for component in kosaraju_scc(&lacking) {
        let mut found = FixedBitSet::with_capacity(packages.len());
        for dependency in component.iter().flat_map(|&package| package_subgraph.neighbors(package))
        {
            if let Some(&index) = index_by_package.get(&dependency) {
                found.insert(index);
            } else if let Some(&other) = component_by_lacking.get(&dependency) {
                found.union_with(&lacking_components[other]);
            }
            // Otherwise, `dependency` is in this same component.
        }
        component_by_lacking
            .extend(component.into_iter().map(|package| (package, lacking_components.len())));
        lacking_components.push(found);
    }

    packages.iter().map(move |&package| {
        let mut found = FixedBitSet::with_capacity(packages.len());
        for dependency in package_subgraph.neighbors(package) {
            if let Some(&index) = index_by_package.get(&dependency) {
                found.insert(index);
            } else {
                found.union_with(&lacking_components[component_by_lacking[&dependency]]);
            }
        }
        found
    })
}

#[cfg(test)]
mod tests {
    use petgraph::Direction;

    use super::*;

    type Edges = BTreeSet<(usize, usize)>;

    /// The definition of the edges: remove the task-lacking packages one by one, each
    /// time connecting all predecessors of the removed package to all its successors.
    fn edges_by_removal(graph: &DiGraphMap<PackageNodeIndex, ()>, has_task: &[bool]) -> Edges {
        let mut remaining = graph.clone();
        for package in graph.nodes().filter(|package| !has_task[package.index()]) {
            let predecessors: Vec<_> =
                remaining.neighbors_directed(package, Direction::Incoming).collect();
            let successors: Vec<_> =
                remaining.neighbors_directed(package, Direction::Outgoing).collect();
            for &predecessor in &predecessors {
                for &successor in &successors {
                    remaining.add_edge(predecessor, successor, ());
                }
            }
            remaining.remove_node(package);
        }
        remaining.all_edges().map(|(from, to, ())| (from.index(), to.index())).collect()
    }

    /// Check `find_dependencies` against [`edges_by_removal`], and return the edges.
    #[track_caller]
    fn check(edges: &[(usize, usize)], has_task: &[bool]) -> Edges {
        let mut graph = DiGraphMap::new();
        for package in 0..has_task.len() {
            graph.add_node(PackageNodeIndex::new(package));
        }
        for &(from, to) in edges {
            graph.add_edge(PackageNodeIndex::new(from), PackageNodeIndex::new(to), ());
        }
        let packages: Vec<_> = graph.nodes().filter(|package| has_task[package.index()]).collect();

        let found: Edges = packages
            .iter()
            .zip(find_dependencies(&graph, &packages))
            .flat_map(|(from, dependencies)| {
                dependencies
                    .ones()
                    .map(|to| (from.index(), packages[to].index()))
                    .collect::<Vec<_>>()
            })
            .collect();
        assert_eq!(found, edges_by_removal(&graph, has_task), "{edges:?} {has_task:?}");
        found
    }

    fn bits(value: usize, count: usize) -> Vec<bool> {
        (0..count).map(|bit| value >> bit & 1 == 1).collect()
    }

    /// Every graph of up to 3 packages, self-edges included, with every choice of the
    /// packages that have the task.
    #[test]
    fn all_graphs_of_three_packages() {
        for count in 0..=3 {
            let pairs: Vec<_> =
                (0..count).flat_map(|from| (0..count).map(move |to| (from, to))).collect();
            for present in 0..1 << pairs.len() {
                let present = bits(present, pairs.len());
                let edges: Vec<_> = pairs
                    .iter()
                    .zip(present)
                    .filter_map(|(&pair, is)| is.then_some(pair))
                    .collect();
                for has_task in 0..1 << count {
                    check(&edges, &bits(has_task, count));
                }
            }
        }
    }

    /// Larger graphs, where several cycles and shared task-lacking packages can meet.
    #[test]
    fn generated_graphs() {
        let mut state = 1_u64;
        let mut random = |bound: usize| {
            state = state
                .wrapping_mul(6_364_136_223_846_793_005)
                .wrapping_add(1_442_695_040_888_963_407);
            usize::try_from(state >> 33).unwrap() % bound
        };
        for _ in 0..5000 {
            let count = 4 + random(12);
            let edges: Vec<_> =
                (0..random(count * 3)).map(|_| (random(count), random(count))).collect();
            // None have the task at 0, and all at 4.
            let share = random(5);
            let has_task: Vec<_> = (0..count).map(|_| random(4) < share).collect();
            check(&edges, &has_task);
        }
    }

    #[test]
    fn long_task_lacking_chain() {
        const COUNT: usize = 20_000;
        let mut has_task = vec![false; COUNT];
        has_task[0] = true;
        has_task[COUNT - 1] = true;

        let mut edges: Vec<_> = (1..COUNT).map(|to| (to - 1, to)).collect();
        assert_eq!(check(&edges, &has_task), Edges::from([(0, COUNT - 1)]));

        // Closing the chain into a cycle through both tasks.
        edges.push((COUNT - 1, 0));
        assert_eq!(check(&edges, &has_task), Edges::from([(0, COUNT - 1), (COUNT - 1, 0)]));
    }

    /// A self-edge makes the planner report a cycle, so it matters when there is one.
    #[test]
    fn self_edges() {
        // On a cycle whose other packages lack the task.
        assert_eq!(check(&[(0, 1), (1, 2), (2, 0)], &[true, false, false]), Edges::from([(0, 0)]));
        // On a cycle with another package that has the task.
        assert_eq!(
            check(&[(0, 1), (1, 2), (2, 0)], &[true, false, true]),
            Edges::from([(0, 2), (2, 0)])
        );
        // Leading to a cycle, but not on it.
        assert_eq!(check(&[(0, 1), (1, 2), (2, 1)], &[true, false, false]), Edges::new());
        assert_eq!(check(&[(0, 1), (1, 1)], &[true, false]), Edges::new());
    }
}
