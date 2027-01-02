//! Cancellation scopes: which work Ctrl-C or a failing task stops.

use tokio_util::sync::CancellationToken;

/// The two tokens of a scope, named for what cancelling them does.
#[derive(Clone)]
struct Tokens {
    /// Kills the running processes.
    kill: CancellationToken,
    /// Stops starting tasks, including their cache lookups, and stops caching
    /// results.
    stop: CancellationToken,
}

impl Tokens {
    fn child(&self) -> Self {
        Self { kill: self.kill.child_token(), stop: self.stop.child_token() }
    }

    fn cancel(&self) {
        self.kill.cancel();
        self.stop.cancel();
    }
}

/// Cancellation for one graph level, including the levels nested in it.
///
/// Each token forms a tree that mirrors the nesting of graphs: cancelling a
/// scope's token also cancels the token of every scope nested in it, and of
/// no scope around it.
///
/// - Ctrl-C cancels the root scope's `stop`, through the interrupt token it
///   is a child of, and leaves `kill` alone: the running processes have
///   received the interrupt themselves and may exit gracefully.
/// - A failing task cancels its scope's `fail_target`, both `kill` and
///   `stop`, unless the scope has already stopped. A scope run with
///   `--no-bail` has no target, so a failure there only keeps the failed
///   node's dependents from starting. A bailing scope uses its parent's
///   target when the parent bails too, and itself otherwise. A failure
///   therefore stops the outermost of the nested bailing scopes it is in.
///
/// Failures are reported up as return values and acted on by the graph that
/// owns the failed node, so nothing below a graph cancels its scope.
#[derive(Clone)]
pub struct CancelScope {
    tokens: Tokens,
    /// The tokens that a task failing in this scope cancels, or `None` if the
    /// scope doesn't bail.
    fail_target: Option<Tokens>,
}

impl CancelScope {
    /// The scope of the root graph. Cancelling `interrupt` (Ctrl-C) stops it.
    /// `bail` says whether a failing task stops it.
    pub fn root(interrupt: &CancellationToken, bail: bool) -> Self {
        let tokens = Tokens { kill: CancellationToken::new(), stop: interrupt.child_token() };
        Self { fail_target: bail.then(|| tokens.clone()), tokens }
    }

    /// The scope of a graph nested in this one. `bail` says whether a failing
    /// task stops it.
    pub fn child(&self, bail: bool) -> Self {
        let tokens = self.tokens.child();
        let fail_target = if !bail {
            None
        } else if let Some(target) = &self.fail_target {
            Some(target.clone())
        } else {
            Some(tokens.clone())
        };
        Self { tokens, fail_target }
    }

    /// Acts on a task failing in this scope.
    pub fn fail(&self) {
        if self.is_stopped() {
            return;
        }
        if let Some(target) = &self.fail_target {
            target.cancel();
        }
    }

    /// Whether this scope has stopped: no task may start, and no result may
    /// be cached.
    pub fn is_stopped(&self) -> bool {
        self.tokens.stop.is_cancelled()
    }

    /// A token that kills one spawned process. Cancelling this scope's `kill`
    /// cancels it, and the spawn can cancel it to kill only its own process.
    pub fn spawn_kill_token(&self) -> CancellationToken {
        self.tokens.kill.child_token()
    }

    /// The token that stops a spawn's cache lookup and its caching.
    pub fn stop_token(&self) -> CancellationToken {
        self.tokens.stop.clone()
    }
}
