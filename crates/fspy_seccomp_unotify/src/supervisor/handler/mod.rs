pub mod arg;

use std::io;

use libc::seccomp_notif;

/// How the supervisor should respond to an intercepted syscall notification.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum NotifyAction {
    /// Let the kernel execute the syscall normally (`SECCOMP_USER_NOTIF_FLAG_CONTINUE`).
    Continue,
    /// Skip executing the syscall in the kernel and return `val` directly to the tracee.
    Return(i64),
}

impl From<()> for NotifyAction {
    fn from((): ()) -> Self {
        Self::Continue
    }
}

#[expect(clippy::module_name_repetitions, reason = "clearer as a standalone export")]
pub trait SeccompNotifyHandler {
    fn syscalls() -> &'static [syscalls::Sysno];
    /// Handles a seccomp notification for an intercepted syscall.
    ///
    /// # Errors
    /// Returns an error if the handler fails to process the notification.
    fn handle_notify(&mut self, notify: &seccomp_notif) -> io::Result<NotifyAction>;
}

#[doc(hidden)] // Re-export for use in the macro
pub use syscalls::Sysno;

#[macro_export]
macro_rules! impl_handler {
    ($type:ty: $(
        $(#[$attr:meta])?
        $syscall:ident,
    )* ) => {

    impl $crate::supervisor::handler::SeccompNotifyHandler for $type {
        fn syscalls() -> &'static [$crate::supervisor::handler::Sysno] {
            &[ $(
                $(#[$attr])?
                $crate::supervisor::handler::Sysno::$syscall
            ),* ]
        }
        fn handle_notify(
            &mut self,
            notify: &::libc::seccomp_notif,
        ) -> ::std::io::Result<$crate::supervisor::handler::NotifyAction> {
            $crate::supervisor::handler::arg::Caller::with_pid(notify.pid as _, |caller| {
                // The cast names its type: with `as _`, any `PartialEq<T> for c_int` impl in
                // the dependency graph, such as serde_json's, makes the comparison ambiguous.
                $(
                    $(#[$attr])?
                    if notify.data.nr == $crate::supervisor::handler::Sysno::$syscall as ::libc::c_int {
                        return self
                            .$syscall(caller, $crate::supervisor::handler::arg::FromNotify::from_notify(notify)?)
                            .map(::core::convert::Into::into);
                    }
                )*
                Ok($crate::supervisor::handler::NotifyAction::Continue)
            })
        }
    }
    };
}
