use std::sync::Arc;

use serde::Serialize;
use vt_path::AbsolutePath;
use vt_str::Str;

/// The output of an in-process execution.
#[derive(Debug)]
pub struct InProcessExecutionOutput {
    /// The standard output of the execution.
    pub stdout: Vec<u8>,
    // stderr, exit code, etc can be added later
}

/// An in-process execution item
#[derive(Debug, Serialize)]
pub struct InProcessExecution {
    kind: InProcessExecutionKind,
}

impl InProcessExecution {
    /// Execute the in-process execution and return the output.
    #[must_use]
    pub fn execute(&self) -> InProcessExecutionOutput {
        match &self.kind {
            InProcessExecutionKind::Echo { strings, trailing_newline } => {
                let mut stdout = Vec::new();
                for s in strings {
                    stdout.extend_from_slice(s.as_bytes());
                    stdout.push(b' ');
                }
                stdout.pop(); // remove last space
                if *trailing_newline {
                    stdout.push(b'\n');
                }
                InProcessExecutionOutput { stdout }
            }
        }
    }
}

impl InProcessExecution {
    /// Whether executing it can create, change or remove files. If so, cache
    /// lookups that start afterwards must look at the files again.
    #[must_use]
    pub const fn changes_files(&self) -> bool {
        match &self.kind {
            InProcessExecutionKind::Echo { .. } => false,
        }
    }

    /// The built-in's name, such as `echo`.
    #[must_use]
    pub const fn name(&self) -> &'static str {
        match &self.kind {
            InProcessExecutionKind::Echo { .. } => "echo",
        }
    }

    /// The built-in's arguments, as written.
    #[must_use]
    pub fn args(&self) -> Vec<Str> {
        match &self.kind {
            InProcessExecutionKind::Echo { strings, trailing_newline } => {
                let no_newline = (!trailing_newline).then(|| Str::from("-n"));
                no_newline.into_iter().chain(strings.iter().cloned()).collect()
            }
        }
    }
}

/// The kind of an in-process execution.
#[derive(Debug, Serialize)]
enum InProcessExecutionKind {
    /// echo command
    Echo {
        /// strings to print, spaced by ' '
        strings: Vec<Str>,
        /// whether to print a trailing newline
        trailing_newline: bool,
    },
}

impl InProcessExecution {
    pub fn get_builtin_execution(
        name: &str,
        mut args: impl Iterator<Item = impl AsRef<str>>,
        _cwd: &Arc<AbsolutePath>,
    ) -> Option<Self> {
        match name {
            "echo" => {
                let mut strings = Vec::new();
                #[expect(
                    clippy::option_if_let_else,
                    reason = "side effect (push to strings) makes map_or unsuitable"
                )]
                let trailing_newline = if let Some(first_arg) = args.next() {
                    let first_arg = first_arg.as_ref();
                    if first_arg == "-n" {
                        false
                    } else {
                        strings.push(first_arg.into());
                        true
                    }
                } else {
                    true
                };
                strings.extend(args.map(|s| s.as_ref().into()));
                Some(Self { kind: InProcessExecutionKind::Echo { strings, trailing_newline } })
            }
            _ => None,
        }
    }
}
