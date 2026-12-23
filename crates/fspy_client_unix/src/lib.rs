//! Reusable Unix client for reporting file accesses to the fspy supervisor.

// Compile as an empty crate on targets other than macOS.
#![cfg(target_os = "macos")]

pub mod convert;

use std::{alloc::Allocator, ffi::OsStr, fmt::Debug, os::unix::ffi::OsStrExt as _, path::Path};

use convert::{ToAbsolutePath, ToAccessMode};
use fspy_exec::{ExecResolveConfig, RawExec};
use fspy_shared::ipc::{self, AccessMode, AccessSender};
use fspy_shared_unix::{
    payload::{EncodedPayload, decode_payload_from_env},
    spawn::handle_exec,
};

pub struct Client<'a> {
    encoded_payload: EncodedPayload<'a>,
    ipc_sender: Option<AccessSender>,
}

// Seals the view-only design: the client holds views of leaked memory and
// the sender, never an allocator. A retained allocator handle is
// interior-mutable and would fail this assertion. (`Sender`'s own manual
// `Send`/`Sync` impls are the one audited exception the check trusts.)
const _: () = {
    const fn assert_send_sync<T: Send + Sync>() {}
    assert_send_sync::<Client<'static>>();
};

impl Debug for Client<'_> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Client").finish()
    }
}

impl<'a> Client<'a> {
    /// Constructs a client from the encoded payload in the process
    /// environment, leaking the payload's storage into `allocator`.
    ///
    /// The sender's temporary path decode also comes from `allocator` and
    /// drops before this returns; a bump allocator gets that space back,
    /// since the block is its most recent allocation. `A: 'a` bounds the
    /// client's lifetime — a `'static` allocator yields a `Client<'static>`
    /// with no further ceremony — and the client never retains the
    /// allocator itself (see the `Send + Sync` assertion above).
    ///
    /// # Panics
    ///
    /// Panics when the payload is missing, malformed, or cannot be decoded,
    /// and when the channel is there but cannot be attached to (see
    /// [`ChannelConf::sender`](fspy_shared::ipc::channel::ChannelConf::sender)).
    pub fn from_env(
        envs: impl Iterator<Item = fspy_nostd::env::Entry>,
        allocator: impl Allocator + Clone + 'a,
    ) -> Self {
        let encoded_payload = decode_payload_from_env(envs, allocator.clone()).unwrap();

        // `None` when the channel is already closed — because the root target
        // exited, the channel overflowed, or an earlier process aborted
        // tracking. Nothing is said about it: a preload library writing to the
        // traced process's stderr corrupts whatever that process is printing.
        let ipc_sender = encoded_payload.payload.ipc_channel_conf.sender(allocator);

        Self { encoded_payload, ipc_sender }
    }

    /// Whether the supervisor verified that this macOS version's
    /// `posix_spawn_file_actions_t` matches the XNU layout read by
    /// [`fspy_shared_unix::spawn::open_directory`].
    #[must_use]
    pub const fn spawn_file_actions_layout_verified(&self) -> bool {
        self.encoded_payload.payload.spawn_file_actions_layout_verified
    }

    fn send(&self, mode: AccessMode, path: &Path) {
        let Some(ipc_sender) = &self.ipc_sender else {
            return;
        };
        let path_bytes = path.as_os_str().as_bytes();
        if path_bytes.starts_with(b"/dev/") {
            return;
        }
        // The interception proceeds whether or not the record could be
        // sent — a preload library can never panic its host process.
        ipc_sender.send(&mode.with_path(ipc::Path::from_bytes(path_bytes)));
    }

    /// Resolves and reports an exec, returning the transformed arguments to
    /// forward.
    ///
    /// # Safety
    ///
    /// `raw_exec` must contain the valid C strings and pointer arrays required
    /// by [`RawExec::to_exec`]. The returned `RawExec` points into
    /// `allocator`, and must not be used after `allocator` is dropped.
    ///
    /// # Errors
    ///
    /// Returns errors from exec resolution or platform preparation.
    pub unsafe fn handle_exec<A: Allocator>(
        &self,
        config: ExecResolveConfig,
        raw_exec: RawExec,
        allocator: &A,
    ) -> nix::Result<RawExec> {
        // SAFETY: raw_exec contains valid pointers to C strings and
        // null-terminated arrays, as provided by the caller.
        let mut exec = unsafe { raw_exec.to_exec(allocator) };
        handle_exec(&mut exec, config, &self.encoded_payload, |path| {
            self.send(AccessMode::Read, path);
        })?;
        Ok(RawExec::from_exec(exec))
    }

    /// Reports one intercepted file access.
    ///
    /// A path that has no absolute form is not reported: a null one, a
    /// relative one at an invalid descriptor, or one relative to a directory
    /// whose own path can't be read. The caller forwards the call either way.
    pub fn handle_open(
        &self,
        path: impl ToAbsolutePath,
        mode: impl ToAccessMode,
        allocator: impl Allocator,
    ) {
        if let Ok(Some(path)) = path.to_absolute_path(&allocator) {
            self.send(mode.to_access_mode(), Path::new(OsStr::from_bytes(path.as_units())));
        }
    }
}
