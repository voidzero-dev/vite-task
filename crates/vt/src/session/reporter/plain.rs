//! Plain reporter — a standalone [`LeafExecutionReporter`] for single-leaf execution.
//!
//! Used for synthetic executions (e.g., auto-install) where there is no execution graph
//! and no summary is needed. Writes directly to the provided writer with no shared state.

use std::io::Write;

use super::{
    ColorSupport, LeafExecutionReporter, PipeWriters, RetryingWriter, StdioConfig, StdioSuggestion,
    format_cache_hit_message, maybe_strip_writer, write_error_message,
};
// `maybe_strip_writer` is used for the child-process pipe writers; reporter
// output decides colour-vs-plain at format time via the `ColorizeExt` helpers
// in [`super`].
use crate::session::event::{CacheStatus, LeafOutcome};

/// A self-contained [`LeafExecutionReporter`] for single-leaf executions
/// (e.g., `execute_synthetic`).
///
/// This reporter:
/// - Writes cache-hit messages to the provided writer, and errors to the error writer
/// - Has no display info (synthetic executions have no task display)
/// - Does not track stats or print summaries
/// - Supports `silent_if_cache_hit` to suppress output for cached executions
///
/// The exit status is determined by the caller from the `execute_spawn` return value,
/// not from the reporter.
pub struct PlainReporter {
    /// Writer for reporter display output (cache-hit messages).
    writer: Box<dyn Write>,
    /// Writer for errors (stderr).
    error_writer: Box<dyn Write>,
    /// When true, suppresses all output (command line, process output, cache hit message)
    /// for executions that are cache hits.
    silent_if_cache_hit: bool,
    /// Per-stream colour support — stdout decides stripping of the reporter's
    /// own writes and stdout-bound pipe output; stderr decides stripping of
    /// the stderr pipe writer (kept independent so a TTY stderr doesn't get
    /// stripped just because stdout is redirected).
    color_support: ColorSupport,
}

impl PlainReporter {
    /// Create a new plain reporter.
    ///
    /// - `silent_if_cache_hit`: If true, suppress all output when the execution is a cache hit.
    /// - `writer`: Writer for reporter display output.
    /// - `error_writer`: Writer for errors (stderr).
    /// - `color_support`: Per-stream colour-support decision.
    pub fn new(
        silent_if_cache_hit: bool,
        writer: Box<dyn Write>,
        error_writer: Box<dyn Write>,
        color_support: ColorSupport,
    ) -> Self {
        Self { writer, error_writer, silent_if_cache_hit, color_support }
    }
}

impl LeafExecutionReporter for PlainReporter {
    fn start(&mut self, cache_status: &CacheStatus) -> StdioConfig {
        let is_cache_hit = matches!(cache_status, CacheStatus::Hit { .. });
        // PlainReporter is used for single-leaf synthetic executions (e.g., auto-install).
        // Always suggest inherited stdio so the spawned process can be interactive.
        // PlainReporter has no display info (synthetic executions),
        // so there's no command line to print at start.
        //
        // When silent_if_cache_hit is enabled and we have a cache hit, return
        // sink writers that discard output — the cache replay in execute_spawn
        // writes directly to these writers, so this is the reporter's only way
        // to suppress replayed output.
        if self.silent_if_cache_hit && is_cache_hit {
            StdioConfig {
                suggestion: StdioSuggestion::Inherited,
                writers: PipeWriters {
                    stdout_writer: Box::new(std::io::sink()),
                    stderr_writer: Box::new(std::io::sink()),
                },
            }
        } else {
            StdioConfig {
                suggestion: StdioSuggestion::Inherited,
                writers: PipeWriters {
                    stdout_writer: maybe_strip_writer(
                        Box::new(RetryingWriter::new(std::io::stdout())),
                        self.color_support.stdout,
                    ),
                    stderr_writer: maybe_strip_writer(
                        Box::new(RetryingWriter::new(std::io::stderr())),
                        self.color_support.stderr,
                    ),
                },
            }
        }
    }

    fn finish(mut self: Box<Self>, outcome: LeafOutcome) {
        if matches!(outcome, LeafOutcome::CacheHit { .. }) {
            // For cache hits, print the "cache hit" message (unless silent).
            if !self.silent_if_cache_hit {
                let line = format_cache_hit_message();
                let _ = self.writer.write_all(line.as_bytes());
                let _ = self.writer.flush();
            }
        } else if let Some(error) = outcome.into_error() {
            write_error_message(&mut *self.error_writer, error);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::session::event::CacheDisabledReason;

    #[test]
    fn plain_reporter_always_suggests_inherited() {
        let mut reporter = PlainReporter::new(
            false,
            Box::new(std::io::sink()),
            Box::new(std::io::sink()),
            ColorSupport::uniform(false),
        );
        let stdio_config =
            reporter.start(&CacheStatus::Disabled(CacheDisabledReason::NoCacheMetadata));
        assert_eq!(stdio_config.suggestion, StdioSuggestion::Inherited);
    }

    #[test]
    fn plain_reporter_suggests_inherited_even_when_silent() {
        let mut reporter = PlainReporter::new(
            true,
            Box::new(std::io::sink()),
            Box::new(std::io::sink()),
            ColorSupport::uniform(false),
        );
        let stdio_config =
            reporter.start(&CacheStatus::Disabled(CacheDisabledReason::NoCacheMetadata));
        assert_eq!(stdio_config.suggestion, StdioSuggestion::Inherited);
    }
}
