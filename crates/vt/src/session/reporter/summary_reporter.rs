//! Summary reporter — wraps an inner reporter and adds summary tracking.
//!
//! This is a decorator that intercepts leaf `start()`/`finish()` to track task
//! results, then renders a summary when the graph execution completes. The inner
//! reporter handles all output formatting (interleaved, labeled, grouped).

use std::{
    cell::{Cell, RefCell},
    io::Write,
    num::NonZeroUsize,
    rc::Rc,
    sync::{Arc, OnceLock},
};

use vt_path::AbsolutePath;
use vt_plan::{ExecutionItemDisplay, LeafExecutionKind};
use vt_str::Str;

use super::{
    ExitStatus, GraphExecutionReporter, GraphExecutionReporterBuilder, LeafExecutionReporter,
    LeafPath, StdioConfig,
};
use crate::session::{
    cache::{LateMissReason, remote::UploadError},
    event::{CacheStatus, LeafOutcome, RunKind},
    reporter::summary::{
        LastRunSummary, LeafSummaryOutcome, SavedError, SpawnOutcome, TaskResult, TaskSummary,
        format_compact_summary, format_full_summary, format_uploads_pending,
    },
};

/// Callback type for persisting the summary (e.g., writing `last-summary.json`).
pub type WriteSummaryFn = Box<dyn FnOnce(&LastRunSummary)>;

/// Builder that wraps an inner builder and adds summary tracking.
pub struct SummaryReporterBuilder {
    inner: Box<dyn GraphExecutionReporterBuilder>,
    workspace_path: Arc<AbsolutePath>,
    writer: Box<dyn Write>,
    show_details: bool,
    write_summary: Option<WriteSummaryFn>,
    program_name: Str,
    run_kind: RunKind,
}

impl SummaryReporterBuilder {
    /// `writer` is the summary output stream. The wrapped inner builder
    /// owns per-stream stripping of the child-process pipe writers; the
    /// reporter's own summary text picks colour-vs-plain at format time
    /// via `ColorizeExt`, so `writer` is stored unwrapped.
    ///
    /// A dry run (`RunKind::Dry`) passes no `write_summary`: its summary isn't
    /// saved, so `vp run --last-details` still shows the last real run.
    pub fn new(
        inner: Box<dyn GraphExecutionReporterBuilder>,
        workspace_path: Arc<AbsolutePath>,
        writer: Box<dyn Write>,
        show_details: bool,
        write_summary: Option<WriteSummaryFn>,
        program_name: Str,
        run_kind: RunKind,
    ) -> Self {
        Self { inner, workspace_path, writer, show_details, write_summary, program_name, run_kind }
    }
}

impl GraphExecutionReporterBuilder for SummaryReporterBuilder {
    fn build(self: Box<Self>) -> Box<dyn GraphExecutionReporter> {
        Box::new(SummaryGraphReporter {
            inner: self.inner.build(),
            tasks: Rc::new(RefCell::new(Vec::new())),
            failed_before_start: Rc::new(Cell::new(false)),
            workspace_path: self.workspace_path,
            writer: self.writer,
            show_details: self.show_details,
            write_summary: self.write_summary,
            program_name: self.program_name,
            run_kind: self.run_kind,
        })
    }
}

/// A finished task's summary, without what may still be on its way: the
/// result of its upload to the remote cache, and the reason of its miss.
struct RecordedTask {
    summary: TaskSummary,
    /// Where the upload's error is set if it fails. `None` if the task didn't
    /// update the cache.
    upload_error: Option<Arc<OnceLock<UploadError>>>,
    /// Where the reason of the task's miss arrives when the task started
    /// without it.
    late_miss_reason: Option<LateMissReason>,
}

struct SummaryGraphReporter {
    inner: Box<dyn GraphExecutionReporter>,
    tasks: Rc<RefCell<Vec<RecordedTask>>>,
    /// Whether a task failed before it started, such as when its cache
    /// couldn't be checked. It isn't in `tasks`, which records only tasks that
    /// started, but it fails the run.
    failed_before_start: Rc<Cell<bool>>,
    workspace_path: Arc<AbsolutePath>,
    writer: Box<dyn Write>,
    show_details: bool,
    write_summary: Option<WriteSummaryFn>,
    program_name: Str,
    run_kind: RunKind,
}

impl GraphExecutionReporter for SummaryGraphReporter {
    fn new_leaf_execution(
        &mut self,
        path: &LeafPath,
        display: &ExecutionItemDisplay,
        leaf_kind: &LeafExecutionKind,
    ) -> Box<dyn LeafExecutionReporter> {
        let inner = self.inner.new_leaf_execution(path, display, leaf_kind);
        Box::new(SummaryLeafReporter {
            inner,
            tasks: Rc::clone(&self.tasks),
            failed_before_start: Rc::clone(&self.failed_before_start),
            display: display.clone(),
            workspace_path: Arc::clone(&self.workspace_path),
        })
    }

    fn uploads_pending(&mut self, count: NonZeroUsize) {
        let _ = self.writer.write_all(&format_uploads_pending(count));
        let _ = self.writer.flush();
    }

    /// Called after the uploads to the remote cache finish and the run has
    /// waited for its late miss reasons, so the uploads' errors and those
    /// reasons are in the summary, and in the saved one.
    fn finish(self: Box<Self>) -> Result<(), ExitStatus> {
        // Let inner reporter finish first (flushes any pending output).
        let inner_result = self.inner.finish();

        let tasks: Vec<TaskSummary> = self
            .tasks
            .take()
            .into_iter()
            .map(|RecordedTask { mut summary, upload_error, late_miss_reason }| {
                if let Some(error) = upload_error.as_deref().and_then(OnceLock::get) {
                    summary.result.set_upload_error(SavedError::new(error));
                }
                if let Some(miss) = late_miss_reason.as_ref().and_then(LateMissReason::get) {
                    summary.result.set_late_miss_reason(miss);
                }
                summary
            })
            .collect();

        let has_infra_errors =
            tasks.iter().any(|t| t.result.error().is_some()) || self.failed_before_start.get();

        let failed_exit_codes: Vec<i32> = tasks
            .iter()
            .filter_map(|t| match &t.result {
                TaskResult::Spawned { outcome: SpawnOutcome::Failed { exit_code }, .. } => {
                    Some(exit_code.get())
                }
                _ => None,
            })
            .collect();

        let result = match (has_infra_errors, failed_exit_codes.as_slice()) {
            (false, []) => Ok(()),
            (false, [code]) =>
            {
                #[expect(
                    clippy::cast_sign_loss,
                    reason = "value is clamped to 1..=255, always positive"
                )]
                Err(ExitStatus((*code).clamp(1, 255) as u8))
            }
            _ => Err(ExitStatus::FAILURE),
        };

        let exit_code = match &result {
            Ok(()) => 0u8,
            Err(status) => status.0,
        };

        let summary = LastRunSummary { tasks, exit_code };

        let summary_buf = if self.show_details {
            format_full_summary(&summary, self.run_kind)
        } else {
            format_compact_summary(&summary, &self.program_name, self.run_kind)
        };

        if let Some(write_summary) = self.write_summary {
            write_summary(&summary);
        }

        // Always flush — even when summary is empty, a preceding spawned process
        // may have written to the same fd via Stdio::inherit().
        {
            let mut writer = self.writer;
            if !summary_buf.is_empty() {
                let _ = writer.write_all(&summary_buf);
            }
            let _ = writer.flush();
        }

        // Use inner result if it failed, otherwise use our computed result.
        inner_result.and(result)
    }
}

/// Leaf reporter wrapper that records task results for the summary.
struct SummaryLeafReporter {
    inner: Box<dyn LeafExecutionReporter>,
    tasks: Rc<RefCell<Vec<RecordedTask>>>,
    failed_before_start: Rc<Cell<bool>>,
    display: ExecutionItemDisplay,
    workspace_path: Arc<AbsolutePath>,
}

impl LeafExecutionReporter for SummaryLeafReporter {
    fn start(&mut self, cache_status: &CacheStatus) -> StdioConfig {
        self.inner.start(cache_status)
    }

    fn finish(self: Box<Self>, outcome: LeafOutcome) {
        // Record task summary before forwarding to inner.
        match LeafSummaryOutcome::from_leaf_outcome(&outcome) {
            LeafSummaryOutcome::Recorded { result, upload_error, late_miss_reason } => {
                let cwd_relative =
                    if let Ok(Some(rel)) = self.display.cwd.strip_prefix(&self.workspace_path) {
                        Str::from(rel.as_str())
                    } else {
                        Str::default()
                    };

                let summary = TaskSummary {
                    package_name: self.display.task_display.package_name.clone(),
                    task_name: self.display.task_display.task_name.clone(),
                    command: self.display.command.clone(),
                    cwd: cwd_relative,
                    result,
                };
                self.tasks.borrow_mut().push(RecordedTask {
                    summary,
                    upload_error,
                    late_miss_reason,
                });
            }
            LeafSummaryOutcome::FailedBeforeStart => {
                self.failed_before_start.set(true);
            }
            LeafSummaryOutcome::Cancelled => {}
        }

        self.inner.finish(outcome);
    }
}

#[cfg(test)]
mod tests {
    use vt_plan::ExecutionItemKind;

    use super::*;
    use crate::session::{
        cache::{CacheMiss, Change, Comparison, Missed},
        event::{
            CacheErrorKind, CacheUpdateOutcome, ExecutionError, LiveSpawnCacheStatus,
            SpawnLeafOutcome,
        },
        reporter::{
            ColorSupport, InterleavedReporterBuilder,
            test_fixtures::{SharedBuffer, spawn_task, test_path},
        },
    };

    #[test]
    fn upload_error_set_after_the_task_finishes_is_in_the_summary() {
        let task = spawn_task("build");
        let item = &task.items[0];
        let ExecutionItemKind::Leaf(leaf_kind) = &item.kind else {
            panic!("test fixture item must be a Leaf");
        };
        let output = SharedBuffer::default();
        let saved = SharedBuffer::default();
        let write_summary: WriteSummaryFn = Box::new({
            let mut saved = saved.clone();
            move |summary| {
                saved.write_all(&format_compact_summary(summary, "vp", RunKind::Real)).unwrap();
            }
        });
        let mut reporter = Box::new(SummaryReporterBuilder::new(
            Box::new(InterleavedReporterBuilder::new(
                test_path(),
                Box::new(std::io::sink()),
                ColorSupport::uniform(false),
                RunKind::Real,
            )),
            test_path(),
            Box::new(output.clone()),
            false,
            Some(write_summary),
            Str::from("vp"),
            RunKind::Real,
        ))
        .build();

        let upload_error = Arc::new(OnceLock::new());
        let mut leaf = reporter.new_leaf_execution(&[], &item.execution_item_display, leaf_kind);
        leaf.start(&CacheStatus::Miss(CacheMiss::NotFound));
        leaf.finish(LeafOutcome::Spawned {
            cache_status: LiveSpawnCacheStatus::Miss(CacheMiss::NotFound.into()),
            outcome: SpawnLeafOutcome::Success {
                cache_update: CacheUpdateOutcome::Updated {
                    upload_error: Arc::clone(&upload_error),
                    bound_to: None,
                },
            },
        });
        reporter.uploads_pending(NonZeroUsize::MIN);
        upload_error.set(UploadError::Interrupted).unwrap();
        reporter.finish().unwrap();

        let summary = "---\nvp run: pkg#build not uploaded to the remote cache: interrupted. \
                       (Run `vp run --last-details` for full details)\n";
        assert_eq!(saved.text().as_str(), summary);
        assert_eq!(
            output.text().as_str(),
            vt_str::format!("Waiting for 1 remote cache upload to finish...\n{summary}").as_str()
        );
    }

    /// A miss reason that arrives after its task finished is in the full
    /// summary, and in the saved one. The task's own line showed the miss
    /// without it.
    #[test]
    fn miss_reason_set_after_the_task_finishes_is_in_the_summary() {
        let task = spawn_task("build");
        let item = &task.items[0];
        let ExecutionItemKind::Leaf(leaf_kind) = &item.kind else {
            panic!("test fixture item must be a Leaf");
        };
        let lines = SharedBuffer::default();
        let output = SharedBuffer::default();
        let saved = SharedBuffer::default();
        let write_summary: WriteSummaryFn = Box::new({
            let mut saved = saved.clone();
            move |summary| {
                saved.write_all(&format_full_summary(summary, RunKind::Real)).unwrap();
            }
        });
        let mut reporter = Box::new(SummaryReporterBuilder::new(
            Box::new(InterleavedReporterBuilder::new(
                test_path(),
                Box::new(lines.clone()),
                ColorSupport::uniform(false),
                RunKind::Real,
            )),
            test_path(),
            Box::new(output.clone()),
            true,
            Some(write_summary),
            Str::from("vp"),
            RunKind::Real,
        ))
        .build();

        let late_reason = LateMissReason::default();
        let mut leaf = reporter.new_leaf_execution(&[], &item.execution_item_display, leaf_kind);
        leaf.start(&CacheStatus::Miss(CacheMiss::NotFound));
        leaf.finish(LeafOutcome::Spawned {
            cache_status: LiveSpawnCacheStatus::Miss(Missed {
                miss: CacheMiss::NotFound,
                late_reason: Some(late_reason.clone()),
            }),
            outcome: SpawnLeafOutcome::Success {
                cache_update: CacheUpdateOutcome::Updated {
                    upload_error: Arc::default(),
                    bound_to: None,
                },
            },
        });
        late_reason.set(CacheMiss::Changed(Comparison {
            changes: vec![Change::InputFiles],
            baseline_duration: None,
            changes_partial: true,
            baseline: None,
        }));
        reporter.finish().unwrap();

        let reason = "Cache miss: input files changed";
        assert!(!lines.text().contains(reason), "{}", lines.text());
        assert!(output.text().contains(reason), "{}", output.text());
        assert_eq!(saved.text(), output.text());
    }

    /// A task whose cache can't be checked fails before it starts, so it isn't
    /// in the summary, but the run still fails, dry or real.
    #[test]
    fn task_that_fails_before_it_starts_fails_the_run() {
        let task = spawn_task("build");
        let item = &task.items[0];
        let ExecutionItemKind::Leaf(leaf_kind) = &item.kind else {
            panic!("test fixture item must be a Leaf");
        };
        for run_kind in [RunKind::Real, RunKind::Dry] {
            let mut reporter = Box::new(SummaryReporterBuilder::new(
                Box::new(InterleavedReporterBuilder::new(
                    test_path(),
                    Box::new(std::io::sink()),
                    ColorSupport::uniform(false),
                    run_kind,
                )),
                test_path(),
                Box::new(std::io::sink()),
                false,
                None,
                Str::from("vp"),
                run_kind,
            ))
            .build();
            let leaf = reporter.new_leaf_execution(&[], &item.execution_item_display, leaf_kind);
            leaf.finish(LeafOutcome::FailedBeforeStart(ExecutionError::Cache {
                kind: CacheErrorKind::Lookup,
                source: anyhow::anyhow!("the cache database can't be read"),
            }));
            assert_eq!(reporter.finish(), Err(ExitStatus::FAILURE), "{run_kind:?}");
        }
    }
}
