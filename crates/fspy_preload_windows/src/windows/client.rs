use std::{cell::UnsafeCell, ffi::CStr, mem::MaybeUninit};

use allocator_api2::alloc::Allocator;
use fspy_detours_sys::DetourCopyPayloadToProcess;
use fspy_shared::{
    ipc::{AccessSender, PathAccess, TrackingLoss},
    windows::{PAYLOAD_ID, Payload},
};
use winapi::{shared::minwindef::BOOL, um::winnt::HANDLE};

pub struct Client<'a> {
    payload: Payload<'a>,
    payload_bytes: &'a [u8],
    ipc_sender: Option<AccessSender>,
}

impl<'a> Client<'a> {
    pub fn from_payload_bytes(payload_bytes: &'a [u8], allocator: impl Allocator) -> Self {
        let payload: Payload<'a> = wincode::deserialize_exact(payload_bytes).unwrap();

        // `None` when the channel is already closed — because the root target
        // exited, the channel overflowed, or an earlier process aborted
        // tracking. Nothing is said about it: a detours DLL writing to the
        // traced process's stderr corrupts whatever that process is printing.
        let ipc_sender = payload.channel_conf.sender(allocator);

        Self { payload, payload_bytes, ipc_sender }
    }

    pub fn send(&self, access: PathAccess<'_>) {
        let Some(sender) = &self.ipc_sender else {
            return;
        };
        // The intercepted call proceeds whether or not the record could be
        // sent; a detours DLL can never panic its host.
        sender.send(&access);
    }

    /// Marks the run's trace incomplete with a structured loss reason, so the
    /// receiver treats it as untracked and the runner does not cache it. Call
    /// it before performing an operation that tracking cannot record (such as
    /// resuming an untracked cross-architecture child process). It does nothing
    /// when this client has no channel sender.
    pub fn report_loss(&self, loss: TrackingLoss<'_>) {
        if let Some(sender) = &self.ipc_sender {
            sender.report_loss(&loss);
        }
    }

    pub unsafe fn prepare_child_process(&self, child_handle: HANDLE) -> BOOL {
        // The payload propagates to children unchanged, so forward the bytes
        // this process was given instead of re-serializing.
        // SAFETY: FFI call to DetourCopyPayloadToProcess with valid handle and payload buffer
        unsafe {
            DetourCopyPayloadToProcess(
                child_handle,
                &PAYLOAD_ID,
                self.payload_bytes.as_ptr().cast(),
                self.payload_bytes.len().try_into().unwrap(),
            )
        }
    }

    pub const fn ansi_dll_path(&self) -> &'a CStr {
        // SAFETY: payload.ansi_dll_path_with_nul is guaranteed to be a valid null-terminated byte string
        unsafe { CStr::from_bytes_with_nul_unchecked(self.payload.ansi_dll_path_with_nul) }
    }
}

/// An `UnsafeCell` that can be a `static`, like the unstable
/// `std::cell::SyncUnsafeCell`: whoever accesses it upholds the aliasing rules.
struct SyncUnsafeCell<T>(UnsafeCell<T>);

// SAFETY: sharing it across threads only hands out the raw pointer from `get`;
// `T: Sync` keeps the shared `&T` that callers build from it sound.
unsafe impl<T: Sync> Sync for SyncUnsafeCell<T> {}

impl<T> SyncUnsafeCell<T> {
    const fn new(value: T) -> Self {
        Self(UnsafeCell::new(value))
    }

    const fn get(&self) -> *mut T {
        self.0.get()
    }
}

static CLIENT: SyncUnsafeCell<MaybeUninit<Client<'static>>> =
    SyncUnsafeCell::new(MaybeUninit::uninit());

pub unsafe fn set_global_client(client: Client<'static>) {
    // SAFETY: called once during DLL_PROCESS_ATTACH before any concurrent access
    unsafe { *CLIENT.get() = MaybeUninit::new(client) }
}

pub unsafe fn global_client() -> &'static Client<'static> {
    // SAFETY: CLIENT is initialized via set_global_client during DLL_PROCESS_ATTACH
    unsafe { (*CLIENT.get()).assume_init_ref() }
}
