//! Per-task colors for the `[pkg#task]` labels of `--log labeled` and `--log grouped`.

use std::sync::Arc;

use owo_colors::Style;
use rustc_hash::FxHashMap;
use vt_path::AbsolutePath;
use vt_plan::{ExecutionGraph, ExecutionItemDisplay, ExecutionItemKind};
use vt_str::Str;

/// Colors the labels cycle through. Only normal colors: bright yellow and
/// bright cyan are hard to read on light backgrounds, and some themes, such
/// as Solarized, map the bright colors to grays. Red marks errors and blue
/// the command after the label, so they are left out.
const PALETTE: [Style; 4] =
    [Style::new().cyan(), Style::new().magenta(), Style::new().yellow(), Style::new().green()];

/// The label color of each task in a run.
///
/// Tasks get the palette's colors in the order their first command appears
/// in the execution plan, nested `vp run` plans included, so a task keeps its
/// color for the whole run and between runs of the same plan. A task whose
/// command is split by `&&` keeps one color for all its parts. A `pre` or
/// `post` script prints its own name in the label, so it gets its own color.
#[derive(Debug, Default)]
pub struct LabelColors {
    by_task: FxHashMap<(Arc<AbsolutePath>, Str), Style>,
}

impl LabelColors {
    pub fn new(graph: &ExecutionGraph) -> Self {
        let mut colors = Self::default();
        colors.assign(graph);
        colors
    }

    fn assign(&mut self, graph: &ExecutionGraph) {
        for task in graph.graph.node_weights() {
            for item in &task.items {
                match &item.kind {
                    ExecutionItemKind::Leaf(_) => {
                        let next = PALETTE[self.by_task.len() % PALETTE.len()];
                        // Key on what the label prints, which for a `pre` or
                        // `post` script is the script's name, not the task's.
                        let display = &item.execution_item_display.task_display;
                        self.by_task
                            .entry((Arc::clone(&display.package_path), display.task_name.clone()))
                            .or_insert(next);
                    }
                    ExecutionItemKind::Expanded(nested) => self.assign(nested),
                }
            }
        }
    }

    /// The label style of the task `display` belongs to. Every leaf of the
    /// plan has one; anything else falls back to the palette's first color.
    pub fn style(&self, display: &ExecutionItemDisplay) -> Style {
        let task = &display.task_display;
        self.by_task
            .get(&(Arc::clone(&task.package_path), task.task_name.clone()))
            .copied()
            .unwrap_or(PALETTE[0])
    }
}

#[cfg(test)]
mod tests {
    use vt_plan::execution_graph::AcyclicGraph;

    use super::*;
    use crate::session::reporter::test_fixtures::{spawn_task, test_display};

    fn graph(tasks: impl IntoIterator<Item = vt_plan::TaskExecution>) -> ExecutionGraph {
        ExecutionGraph { graph: AcyclicGraph::from_node_list(tasks), concurrency_limit: 1 }
    }

    #[test]
    fn tasks_cycle_through_the_palette_in_plan_order() {
        let names: Vec<Str> = (0..=PALETTE.len()).map(|i| vt_str::format!("task{i}")).collect();
        let colors = LabelColors::new(&graph(names.iter().map(|name| spawn_task(name))));
        for (i, name) in names.iter().enumerate() {
            assert_eq!(colors.style(&test_display(name)), PALETTE[i % PALETTE.len()], "{name}");
        }
    }

    #[test]
    fn split_commands_keep_one_color() {
        let mut build = spawn_task("build");
        build.items.push(spawn_task("build").items.remove(0));
        let colors = LabelColors::new(&graph([build, spawn_task("test")]));
        assert_eq!(colors.style(&test_display("build")), PALETTE[0]);
        assert_eq!(colors.style(&test_display("test")), PALETTE[1]);
    }

    #[test]
    fn hooks_get_their_own_colors() {
        let mut build = spawn_task("build");
        let mut prebuild = spawn_task("build").items.remove(0);
        prebuild.execution_item_display = test_display("prebuild");
        build.items.insert(0, prebuild);
        let colors = LabelColors::new(&graph([build, spawn_task("test")]));
        assert_eq!(colors.style(&test_display("prebuild")), PALETTE[0]);
        assert_eq!(colors.style(&test_display("build")), PALETTE[1]);
        assert_eq!(colors.style(&test_display("test")), PALETTE[2]);
    }

    #[test]
    fn nested_plans_continue_the_palette() {
        let mut ci = spawn_task("ci");
        ci.items[0].kind = ExecutionItemKind::Expanded(graph([spawn_task("lint")]));
        let colors = LabelColors::new(&graph([ci, spawn_task("test")]));
        // `ci` only expands into a nested plan and prints no label of its own.
        assert_eq!(colors.style(&test_display("lint")), PALETTE[0]);
        assert_eq!(colors.style(&test_display("test")), PALETTE[1]);
    }
}
