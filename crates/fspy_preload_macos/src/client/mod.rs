//! Reports the file accesses of this process to the fspy supervisor.

pub mod convert;

use core::{
    alloc::Allocator,
    fmt::Debug,
    ptr::null_mut,
    sync::atomic::{AtomicPtr, Ordering},
};

use convert::{ToAbsolutePath, ToAccessMode};
use fspy_exec::{ExecResolveConfig, RawExec};
use fspy_protocol::{
    access::{AccessMode, AccessSender, Path, PathAccess},
    macos::{Injection, PrepareExecError},
};

pub struct Client<'a> {
    injection: Injection<'a>,
    sender: AccessSender,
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
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        f.debug_struct("Client").finish()
    }
}

impl<'a> Client<'a> {
    /// Constructs a client from the injection in the process environment,
    /// leaking the injection's storage into `allocator`.
    ///
    /// The sender's temporary path decode also comes from `allocator` and
    /// drops before this returns; a bump allocator gets that space back,
    /// since the block is its most recent allocation. `A: 'a` bounds the
    /// client's lifetime — a `'static` allocator yields a `Client<'static>`
    /// with no further ceremony — and the client never retains the
    /// allocator itself (see the `Send + Sync` assertion above).
    ///
    /// Returns `None` when the payload is missing, malformed, or cannot be
    /// decoded, for example a leaked `DYLD_INSERT_LIBRARIES` in a sandbox
    /// that clears the environment. The host process then runs untracked
    /// rather than dying in its preload constructor.
    ///
    /// # Panics
    ///
    /// Panics when the payload decodes but the channel is there and cannot
    /// be attached to (see
    /// [`ChannelConf::sender`](fspy_protocol::channel::ChannelConf::sender)).
    #[must_use]
    pub fn from_env(
        envs: impl Iterator<Item = fspy_os::env::Entry>,
        allocator: impl Allocator + Clone + 'a,
    ) -> Option<Self> {
        let injection = Injection::from_env(envs, allocator.clone()).ok()?;
        let sender = injection.channel().sender(allocator);

        Some(Self { injection, sender })
    }

    /// Whether the supervisor verified that this macOS version's
    /// `posix_spawn_file_actions_t` matches the XNU layout read by
    /// [`fspy_protocol::macos::chdir_actions`].
    #[must_use]
    pub const fn spawn_file_actions_layout_verified(&self) -> bool {
        self.injection.spawn_file_actions_layout_verified()
    }

    fn send(&self, mode: AccessMode, path: &[u8]) {
        if path.starts_with(b"/dev/") {
            return;
        }
        // The interception proceeds whether or not the record could be
        // sent — a preload library can never panic its host process.
        self.sender.send(&mode.with_path(Path::from_bytes(path)));
    }

    /// Reports one intercepted move of a file or folder.
    ///
    /// A target that has no absolute form is not reported, as in
    /// [`Self::handle_open`]. A source that has none is reported as empty, so
    /// the target still is.
    pub fn handle_move(
        &self,
        source: impl ToAbsolutePath,
        target: impl ToAbsolutePath,
        allocator: impl Allocator,
    ) {
        let Some(target) = target.to_absolute_path(&allocator) else {
            return;
        };
        let target = target.as_units();
        if target.starts_with(b"/dev/") {
            return;
        }
        let source = source.to_absolute_path(&allocator);
        let source = source.as_ref().map_or(&[][..], |source| source.as_units());
        self.sender.send(&PathAccess::Move {
            source: Path::from_bytes(source),
            target: Path::from_bytes(target),
        });
    }

    /// Reports one intercepted copy of a file or folder.
    ///
    /// A target that has no absolute form is not reported, as in
    /// [`Self::handle_open`]. A source that has none is reported as empty, so
    /// the target still is.
    pub fn handle_copy(
        &self,
        source: impl ToAbsolutePath,
        target: impl ToAbsolutePath,
        allocator: impl Allocator,
    ) {
        let Some(target) = target.to_absolute_path(&allocator) else {
            return;
        };
        let target = target.as_units();
        if target.starts_with(b"/dev/") {
            return;
        }
        let source = source.to_absolute_path(&allocator);
        let source = source.as_ref().map_or(&[][..], |source| source.as_units());
        self.sender.send(&PathAccess::Copy {
            source: Path::from_bytes(source),
            target: Path::from_bytes(target),
        });
    }

    /// Resolves and reports an exec, returning the transformed arguments to
    /// forward. One that fails because the program can't be tracked is
    /// reported as [`PathAccess::BlockedExec`] too.
    ///
    /// # Safety
    ///
    /// `raw_exec` must contain the valid C strings and pointer arrays required
    /// by [`RawExec::to_exec`]. The returned `RawExec` points into
    /// `allocator`, and must not be used after `allocator` is dropped.
    ///
    /// # Errors
    ///
    /// Fails with the [`PrepareExecError::os_error`] of
    /// [`Injection::prepare_exec`]'s error.
    pub unsafe fn handle_exec<A: Allocator>(
        &self,
        config: ExecResolveConfig,
        raw_exec: RawExec,
        allocator: &A,
    ) -> fspy_os::Result<RawExec> {
        // SAFETY: raw_exec contains valid pointers to C strings and
        // null-terminated arrays, as provided by the caller.
        let mut exec = unsafe { raw_exec.to_exec(allocator) };
        self.injection
            .prepare_exec(&mut exec, config, |path| self.send(AccessMode::Read, path))
            .map_err(|error| {
                if error == PrepareExecError::NotInjectable {
                    let absolute = fspy_exec::absolute(&exec.program, config.cwd(), allocator);
                    let program = absolute.as_ref().unwrap_or(&exec.program);
                    self.sender.send(&PathAccess::BlockedExec(Path::from_bytes(program)));
                }
                error.os_error()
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
        if let Some(path) = path.to_absolute_path(&allocator) {
            self.send(mode.to_access_mode(), path.as_units());
        }
    }
}

/// Null until [`init_client`] has run.
static CLIENT: AtomicPtr<Client<'static>> = AtomicPtr::new(null_mut());

pub fn global_client() -> Option<&'static Client<'static>> {
    // SAFETY: the pointer is null or the one that `init_client` stored, which
    // is to a static that nothing writes to again.
    unsafe { CLIENT.load(Ordering::Acquire).as_ref() }
}

// The handler needs no re-entry guard: dyld never applies `__interpose`
// tuples to the interposing image's own bindings, the same exemption every
// `original()` forward relies on.
pub fn handle_open(path: impl ToAbsolutePath, mode: impl ToAccessMode) {
    if let Some(client) = global_client() {
        preserve_errno(|| {
            #[expect(clippy::disallowed_methods, reason = "the interception's one bump")]
            let bump = fspy_os::pooled_bump();
            client.handle_open(path, mode, &bump);
        });
    }
}

/// Reports a move, as [`handle_open`] reports an access of one path.
pub fn handle_move(source: impl ToAbsolutePath, target: impl ToAbsolutePath) {
    if let Some(client) = global_client() {
        preserve_errno(|| {
            #[expect(clippy::disallowed_methods, reason = "the interception's one bump")]
            let bump = fspy_os::pooled_bump();
            client.handle_move(source, target, &bump);
        });
    }
}

/// Reports a copy, as [`handle_open`] reports an access of one path.
pub fn handle_copy(source: impl ToAbsolutePath, target: impl ToAbsolutePath) {
    if let Some(client) = global_client() {
        preserve_errno(|| {
            #[expect(clippy::disallowed_methods, reason = "the interception's one bump")]
            let bump = fspy_os::pooled_bump();
            client.handle_copy(source, target, &bump);
        });
    }
}

/// Runs `f` and puts `errno` back to what it was.
///
/// A successful call leaves `errno` alone, and some callers rely on it: after
/// `readdir` returns null, a changed `errno` means an error rather than the
/// end of the directory.
pub fn preserve_errno<T>(f: impl FnOnce() -> T) -> T {
    // SAFETY: `__error` returns a valid pointer to the calling thread's errno
    let errno = unsafe { libc::__error() };
    // SAFETY: as above
    let saved = unsafe { errno.read() };
    let result = f();
    // SAFETY: as above, and `f` ran on this same thread
    unsafe { errno.write(saved) };
    result
}

// The process running this library's own unit tests is not a tracked one.
#[cfg_attr(not(test), ctor::ctor(unsafe))]
#[cfg_attr(test, expect(dead_code, reason = "runs only in tracked processes"))]
fn init_client() {
    // The attach's storage: one page-backed bump housed in a static, so
    // its borrow is 'static by construction and the client comes out as
    // Client<'static> with no lifetime promotion anywhere. The bump is not
    // Sync, so this handle cannot be stored globally by any safe code, and
    // the Send/Sync assertion on Client proves the client keeps no handle.
    static BUMP: static_cell::StaticCell<fspy_os::PageBump> = static_cell::StaticCell::new();
    static STORAGE: static_cell::StaticCell<Client<'static>> = static_cell::StaticCell::new();

    // Never panic here: a panic in a preload constructor aborts the host
    // process. When the environment cannot be read or carries no valid
    // payload, CLIENT stays unset and the process runs untracked.
    let bump: &'static fspy_os::PageBump = BUMP.init(fspy_os::page_bump());
    // SAFETY: the ctor only reads the process environment while constructing
    // the client and does not retain borrowed environment views.
    let client = unsafe { fspy_os::env::current() }
        .ok()
        .and_then(|current| Client::from_env(current.envs(), bump));
    if let Some(client) = client {
        CLIENT.store(STORAGE.init(client), Ordering::Release);
    }
}
