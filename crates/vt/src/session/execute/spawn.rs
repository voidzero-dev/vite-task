//! Spawning task processes, tracked by fspy or not.
//!
//! Two entry points enforce valid stdio/tracking combinations at compile time:
//! - [`spawn_piped`] pipes stdout/stderr (optionally under fspy tracking) and
//!   returns a [`PipedChild`] with coupled [`ChildPipes`].
//! - [`spawn_inherited`] inherits stdio directly (never fspy-tracked).
//!
//! Both hand back a [`TaskProcess`] to wait on. Draining pipes is
//! [`super::pipe`]'s job; normalizing fspy path accesses is
//! [`super::tracked_accesses`]'s (only compiled when `cfg(fspy)` is on).

use std::{ffi::OsStr, io, process::Stdio};

#[cfg(fspy)]
use fspy::{PathAccess, PathAccessIterable, TrackingIncomplete};
use tokio::process::{Child, ChildStderr, ChildStdout, Command};
use tokio_util::sync::CancellationToken;
use vt_plan::SpawnCommand;
use vt_str::Str;

/// Whether a piped child runs under fspy filesystem tracing.
///
/// Inherited stdio cannot be combined with fspy tracing, so tracking is only
/// accepted by [`spawn_piped`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PipedMode {
    /// Plain tokio process without filesystem tracing.
    Plain,
    /// Tracked with fspy when `cfg(fspy)` is enabled; falls back to a plain
    /// tokio process on targets without `cfg(fspy)`.
    Tracked,
}

/// Coupled stdout/stderr pipes from a piped child process.
///
/// Both pipes are always created together, so half-piped states are
/// unrepresentable.
pub struct ChildPipes {
    pub stdout: ChildStdout,
    pub stderr: ChildStderr,
}

/// A task process spawned with piped stdout/stderr.
pub struct PipedChild {
    pub pipes: ChildPipes,
    pub process: TaskProcess,
}

/// A spawned task process to wait on.
///
/// On Windows it holds a Job Object, so dropping it kills the descendants
/// the process left running (e.g., node.exe via a .cmd shim).
pub struct TaskProcess {
    child: Child,
    #[cfg(fspy)]
    tracking: Option<Tracking>,
    #[cfg(windows)]
    job: super::win_job::OwnedJobHandle,
}

/// How fspy tracks a [`PipedMode::Tracked`] process.
#[cfg(fspy)]
enum Tracking {
    /// fspy collects the process's accesses.
    Tracked(fspy::Tracker),
    /// The current process is already tracked by an outer fspy session, so
    /// the child was spawned without starting a second tracker.
    Nested,
    /// Tracking was requested but the tracked spawn failed, so the child ran
    /// untracked.
    Unavailable,
}

/// Outcome of fspy filesystem tracking for a [`PipedMode::Tracked`] child.
#[cfg(fspy)]
pub enum TrackedAccesses {
    /// fspy tracked this process and collected its accesses.
    Recorded(PathAccessIterable),
    /// fspy tracked this process, but could not record everything it did.
    Incomplete(TrackingIncomplete),
    /// The current process is already tracked by an outer fspy session, so the
    /// child was spawned without starting a second tracer.
    NestedTracking,
    /// Tracking was requested but the tracked spawn failed, so the child ran
    /// untracked.
    Unavailable,
}

/// Result of waiting for a child to exit.
pub struct ChildOutcome {
    pub exit_status: std::process::ExitStatus,
    /// fspy tracking outcome. `Some` iff spawned with [`PipedMode::Tracked`].
    #[cfg(fspy)]
    pub path_accesses: Option<TrackedAccesses>,
}

impl ChildOutcome {
    /// The programs fspy didn't let the task start, because it can't track
    /// them, each once. Empty if the task wasn't tracked, or not completely.
    pub fn blocked_programs(&self) -> Vec<Str> {
        #[cfg(fspy)]
        if let Some(TrackedAccesses::Recorded(accesses)) = &self.path_accesses {
            let mut programs: Vec<Str> = Vec::new();
            for access in accesses.iter() {
                if let PathAccess::BlockedExec(program) = access {
                    let program = vt_str::format!("{}", program.to_path().display());
                    if !programs.contains(&program) {
                        programs.push(program);
                    }
                }
            }
            return programs;
        }
        Vec::new()
    }
}

/// Spawn a command with piped stdout/stderr (`stdin` set to `/dev/null`) and
/// optional fspy filesystem tracking.
///
/// `extra_envs` are applied **after** `cmd.spawn_envs`, so runtime-injected
/// entries (e.g. the runner's IPC name + napi addon path) override any
/// same-named key from the plan.
///
/// On builds without `cfg(fspy)`, [`PipedMode::Tracked`] falls back to a
/// plain tokio process.
///
/// When fspy is requested but the tracked spawn itself fails (for example
/// because tracking cannot start), the command falls back to an untracked
/// spawn and reports [`TrackedAccesses::Unavailable`], so the run is not
/// cached. A task must never fail to run because its tracing did.
#[tracing::instrument(level = "debug", skip_all)]
pub fn spawn_piped(
    cmd: &SpawnCommand,
    mode: PipedMode,
    extra_envs: &[(&OsStr, &OsStr)],
) -> anyhow::Result<PipedChild> {
    #[cfg(fspy)]
    let tracking = match mode {
        PipedMode::Tracked => {
            let mut fspy_cmd = build_fspy_command(cmd, extra_envs);
            fspy_cmd.stdin(Stdio::null()).stdout(Stdio::piped()).stderr(Stdio::piped());
            match fspy_cmd.spawn() {
                Ok((child, tracker)) => {
                    return PipedChild::new(child, Some(Tracking::Tracked(tracker)));
                }
                Err(fspy::error::SpawnError::AlreadyTraced) => {
                    tracing::debug!(
                        "already tracked by an outer fspy session; spawning without a second tracer"
                    );
                    Some(Tracking::Nested)
                }
                Err(err @ fspy::error::SpawnError::NotInjectable { .. }) => {
                    return Err(anyhow::anyhow!(
                        "{err}. Try one of these:
  - Install another build of it, such as from Homebrew, and use that in the command.
  - Set `input` and `output` for this task in your Vite config. This turns off its automatic file tracking."
                    ));
                }
                Err(err) => {
                    tracing::warn!("fspy spawn failed, falling back to untracked spawn: {err:#}");
                    Some(Tracking::Unavailable)
                }
            }
        }
        PipedMode::Plain => None,
    };
    #[cfg(not(fspy))]
    let _ = mode;

    let mut tokio_cmd = build_tokio_command(cmd, extra_envs);
    #[cfg(fspy)]
    if matches!(tracking, Some(Tracking::Tracked(_) | Tracking::Nested)) {
        tokio_cmd.env("FSPY", "1");
    }
    tokio_cmd.stdin(Stdio::null()).stdout(Stdio::piped()).stderr(Stdio::piped());
    PipedChild::new(
        tokio_cmd.spawn()?,
        #[cfg(fspy)]
        tracking,
    )
}

/// Spawn a command with stdin/stdout/stderr inherited from the parent.
///
/// Inherited spawns never run under fspy tracking. On Unix, this also clears
/// `FD_CLOEXEC` on fds 0-2 (libuv workaround —
/// <https://github.com/libuv/libuv/issues/2062>).
#[tracing::instrument(level = "debug", skip_all)]
pub fn spawn_inherited(cmd: &SpawnCommand) -> anyhow::Result<TaskProcess> {
    let mut tokio_cmd = build_tokio_command(cmd, &[]);
    tokio_cmd.stdin(Stdio::inherit()).stdout(Stdio::inherit()).stderr(Stdio::inherit());
    // libuv (used by Node.js) marks stdin/stdout/stderr as close-on-exec;
    // without this fix the child reopens fds 0-2 as /dev/null after exec.
    // See: https://github.com/libuv/libuv/issues/2062
    // SAFETY: the pre_exec closure only performs fcntl operations on
    // stdio fds, which is safe in a post-fork context.
    #[cfg(unix)]
    unsafe {
        tokio_cmd.pre_exec(clear_stdio_cloexec);
    }
    Ok(TaskProcess::new(
        tokio_cmd.spawn()?,
        #[cfg(fspy)]
        None,
    )?)
}

impl PipedChild {
    fn new(mut child: Child, #[cfg(fspy)] tracking: Option<Tracking>) -> anyhow::Result<Self> {
        let pipes = ChildPipes {
            stdout: child.stdout.take().expect("stdout was configured as Stdio::piped()"),
            stderr: child.stderr.take().expect("stderr was configured as Stdio::piped()"),
        };
        let process = TaskProcess::new(
            child,
            #[cfg(fspy)]
            tracking,
        )?;
        Ok(Self { pipes, process })
    }
}

impl TaskProcess {
    #[cfg_attr(
        not(windows),
        expect(
            clippy::unnecessary_wraps,
            clippy::missing_const_for_fn,
            reason = "only Windows assigns a job object, which is fallible"
        )
    )]
    fn new(child: Child, #[cfg(fspy)] tracking: Option<Tracking>) -> io::Result<Self> {
        // On Windows, assign the child to a Job Object so that killing the
        // child also kills all its descendants.
        #[cfg(windows)]
        let job = super::win_job::assign_to_kill_on_close_job(
            child.raw_handle().expect("a child that was just spawned has a process handle"),
        )?;
        Ok(Self {
            child,
            #[cfg(fspy)]
            tracking,
            #[cfg(windows)]
            job,
        })
    }

    /// Waits for the process to exit, killing it (and on Windows its
    /// descendants) first if `cancellation_token` fires.
    ///
    /// fspy tracking ends here, when the process exits: accesses that
    /// descendants make after it are not collected.
    pub async fn wait(
        &mut self,
        cancellation_token: &CancellationToken,
    ) -> io::Result<ChildOutcome> {
        let exit_status = tokio::select! {
            status = self.child.wait() => status?,
            () = cancellation_token.cancelled() => {
                self.child.start_kill()?;
                // Eagerly kill descendants; KILL_ON_JOB_CLOSE on drop is a backstop.
                #[cfg(windows)]
                self.job.terminate();
                self.child.wait().await?
            }
        };
        Ok(ChildOutcome {
            exit_status,
            #[cfg(fspy)]
            path_accesses: self.tracking.take().map(|tracking| match tracking {
                Tracking::Tracked(tracker) => match tracker.finish() {
                    Ok(accesses) => TrackedAccesses::Recorded(accesses),
                    Err(reason) => TrackedAccesses::Incomplete(reason),
                },
                Tracking::Nested => TrackedAccesses::NestedTracking,
                Tracking::Unavailable => TrackedAccesses::Unavailable,
            }),
        })
    }
}

/// Overrides fspy's access buffer capacity with a byte count. Internal: it
/// exists so a test can shrink the buffer until a run overruns it, and
/// nothing outside this repository should set it.
#[cfg(fspy)]
const FSPY_SHM_CAPACITY_ENV: &str = "VP_RUN_INTERNAL_FSPY_SHM_CAPACITY";

/// Builds the tracked command that runs `cmd`.
///
/// # Panics
///
/// When [`FSPY_SHM_CAPACITY_ENV`] is set to something that is not a byte
/// count. It is ours to set, so a value we cannot read is a mistake worth
/// stopping for rather than quietly ignoring.
#[cfg(fspy)]
fn build_fspy_command(cmd: &SpawnCommand, extra_envs: &[(&OsStr, &OsStr)]) -> fspy::Command {
    let mut fspy_cmd = fspy::Command::new(cmd.program_path.as_path());
    fspy_cmd.args(cmd.args.iter().map(vt_str::Str::as_str));
    fspy_cmd.envs(cmd.spawn_envs.iter());
    fspy_cmd.envs(extra_envs.iter().copied());
    fspy_cmd.current_dir(&*cmd.cwd);
    if let Some(value) = std::env::var_os(FSPY_SHM_CAPACITY_ENV) {
        let capacity = value.to_str().and_then(|value| value.parse().ok()).unwrap_or_else(|| {
            panic!("{FSPY_SHM_CAPACITY_ENV} is not a byte count: {}", value.display())
        });
        fspy_cmd.access_buffer_capacity(capacity);
    }
    fspy_cmd
}

fn build_tokio_command(cmd: &SpawnCommand, extra_envs: &[(&OsStr, &OsStr)]) -> Command {
    let mut tokio_cmd = Command::new(cmd.program_path.as_path());
    tokio_cmd.args(cmd.args.iter().map(vt_str::Str::as_str));
    tokio_cmd.env_clear();
    tokio_cmd.envs(cmd.spawn_envs.iter());
    tokio_cmd.envs(extra_envs.iter().copied());
    tokio_cmd.current_dir(&*cmd.cwd);
    tokio_cmd
}

#[cfg(unix)]
#[expect(
    clippy::unnecessary_wraps,
    reason = "signature matches Command::pre_exec's FnMut() -> io::Result<()> contract"
)]
fn clear_stdio_cloexec() -> io::Result<()> {
    use std::os::fd::BorrowedFd;

    use nix::{
        fcntl::{FcntlArg, FdFlag, fcntl},
        libc::{STDERR_FILENO, STDIN_FILENO, STDOUT_FILENO},
    };
    for fd in [STDIN_FILENO, STDOUT_FILENO, STDERR_FILENO] {
        // SAFETY: fds 0-2 are always valid in a post-fork context
        let borrowed = unsafe { BorrowedFd::borrow_raw(fd) };
        if let Ok(flags) = fcntl(borrowed, FcntlArg::F_GETFD) {
            let mut fd_flags = FdFlag::from_bits_retain(flags);
            if fd_flags.contains(FdFlag::FD_CLOEXEC) {
                fd_flags.remove(FdFlag::FD_CLOEXEC);
                let _ = fcntl(borrowed, FcntlArg::F_SETFD(fd_flags));
            }
        }
    }
    Ok(())
}
