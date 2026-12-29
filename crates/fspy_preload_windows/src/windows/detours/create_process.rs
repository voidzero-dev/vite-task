use std::{
    ffi::c_char,
    mem::ManuallyDrop,
    os::windows::io::{AsRawHandle as _, FromRawHandle as _, IntoRawHandle as _, OwnedHandle},
};

use fspy_detours_sys::DetourUpdateProcessWithDll;
use fspy_os::{BorrowedHandle, query_process_image_name_in};
use fspy_protocol::{
    access::{IpcStr, TrackingLoss},
    windows::{DllImportName, unsupported_process_machine},
};
use winapi::{
    shared::{
        minwindef::{BOOL, DWORD, FALSE, LPVOID, TRUE},
        ntdef::{LPCSTR, LPSTR},
    },
    um::{
        errhandlingapi::{GetLastError, SetLastError},
        minwinbase::LPSECURITY_ATTRIBUTES,
        processthreadsapi::{
            CreateProcessA, CreateProcessW, LPPROCESS_INFORMATION, LPSTARTUPINFOA, LPSTARTUPINFOW,
            PROCESS_INFORMATION, ResumeThread, TerminateProcess,
        },
        winbase::CREATE_SUSPENDED,
        winnt::{HANDLE, LPCWSTR, LPWSTR},
    },
};

use crate::windows::{
    client::global_client,
    detour::{Detour, DetourAny},
};

thread_local! {
    static IS_HOOKING_CREATE_PROCESS: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}

struct HookGuard;
impl HookGuard {
    pub fn new() -> Option<Self> {
        let already_hooking = IS_HOOKING_CREATE_PROCESS.with(|c| {
            let v = c.get();
            c.set(true);
            v
        });
        if already_hooking { None } else { Some(Self) }
    }
}
impl Drop for HookGuard {
    fn drop(&mut self) {
        IS_HOOKING_CREATE_PROCESS.with(|c| {
            c.set(false);
        });
    }
}

/// Owns a freshly created suspended child's handles until [`Self::commit`]
/// hands them to the caller.
///
/// Dropping without committing terminates the suspended child, closes both
/// handles via [`OwnedHandle`], and preserves the calling thread's last Win32
/// error across cleanup.
struct PendingChild {
    process: ManuallyDrop<OwnedHandle>,
    thread: ManuallyDrop<OwnedHandle>,
    process_id: DWORD,
    thread_id: DWORD,
}

impl PendingChild {
    /// Wraps the handles from a successful `CreateProcess*` call.
    ///
    /// # Safety
    ///
    /// `pi.hProcess` and `pi.hThread` must be valid, uniquely owned handles.
    unsafe fn from_raw(pi: PROCESS_INFORMATION) -> Self {
        Self {
            // SAFETY: caller guarantees `pi.hProcess` is a valid, uniquely owned Win32 handle.
            process: ManuallyDrop::new(unsafe { OwnedHandle::from_raw_handle(pi.hProcess.cast()) }),
            // SAFETY: caller guarantees `pi.hThread` is a valid, uniquely owned Win32 handle.
            thread: ManuallyDrop::new(unsafe { OwnedHandle::from_raw_handle(pi.hThread.cast()) }),
            process_id: pi.dwProcessId,
            thread_id: pi.dwThreadId,
        }
    }

    fn process_handle(&self) -> HANDLE {
        self.process.as_raw_handle().cast()
    }

    fn borrowed_process_handle(&self) -> BorrowedHandle<'_> {
        // SAFETY: `self.process` stays open for the lifetime of `&self`.
        unsafe { BorrowedHandle::borrow_raw(self.process.as_raw_handle()) }
    }

    fn thread_handle(&self) -> HANDLE {
        self.thread.as_raw_handle().cast()
    }

    /// Commits the child process: transfers handle ownership to
    /// `lp_process_information` when non-null, or closes both handles via
    /// [`OwnedHandle`] when null.
    ///
    /// # Safety
    ///
    /// `lp_process_information` must be null or a valid writable pointer to a
    /// `PROCESS_INFORMATION` struct.
    unsafe fn commit(self, lp_process_information: LPPROCESS_INFORMATION) {
        let mut this = ManuallyDrop::new(self);
        // SAFETY: `this` skips `PendingChild::drop`, so taking each
        // `OwnedHandle` once here transfers ownership cleanly without
        // double-drop.
        let (process, thread) = unsafe {
            (ManuallyDrop::take(&mut this.process), ManuallyDrop::take(&mut this.thread))
        };
        if !lp_process_information.is_null() {
            let pi = PROCESS_INFORMATION {
                hProcess: process.into_raw_handle().cast(),
                hThread: thread.into_raw_handle().cast(),
                dwProcessId: this.process_id,
                dwThreadId: this.thread_id,
            };
            // SAFETY: caller guarantees `lp_process_information` is writable.
            unsafe { *lp_process_information = pi };
        }
        // When `lp_process_information` is null, `process` and `thread` drop
        // here without terminating the child.
    }
}

impl Drop for PendingChild {
    fn drop(&mut self) {
        // SAFETY: preserving the failing Win32 error across cleanup calls.
        let err = unsafe { GetLastError() };
        // SAFETY: `self.process` is a valid handle to the suspended child we
        // failed to prepare or resume.
        unsafe { TerminateProcess(self.process.as_raw_handle().cast(), u32::MAX) };
        // SAFETY: `Drop` runs only for uncommitted children (committed ones
        // skip `Drop` via `ManuallyDrop::new`), so each handle is dropped once
        // here before restoring the thread's last Win32 error.
        unsafe {
            ManuallyDrop::drop(&mut self.process);
            ManuallyDrop::drop(&mut self.thread);
        }
        // SAFETY: restoring the Win32 error after both `OwnedHandle`s closed.
        unsafe { SetLastError(err) };
    }
}

/// Shared implementation for the `CreateProcessW` and `CreateProcessA` detours.
///
/// Spawns the child suspended, then either:
/// - injects our DLL and payload when the child's architecture matches ours,
/// - reports [`TrackingLoss::PreloadAliasFailed`] and lets the child run
///   untracked when it has no [`DllImportName`] for our DLL, or
/// - reports [`TrackingLoss::UnsupportedProcessArchitecture`] and lets the
///   child run untracked when the child uses another architecture (for example,
///   a 32-bit x86 subprocess spawned by a 64-bit process).
///
/// Unlike `DetourCreateProcessWithDllEx*`, this never launches Detours'
/// `rundll32.exe` cross-bitness helper, which otherwise pops up a `RunDLL` error
/// dialog or kills the child because no 32-bit preload DLL is shipped.
///
/// # Safety
///
/// `lp_process_information` must be either null or a valid writable pointer to
/// a `PROCESS_INFORMATION` struct. `create_suspended` must invoke the real
/// `CreateProcessW` or `CreateProcessA` with the passed creation flags and
/// `LPPROCESS_INFORMATION`.
unsafe fn create_process_with_tracking(
    dw_creation_flags: DWORD,
    lp_process_information: LPPROCESS_INFORMATION,
    create_suspended: impl FnOnce(DWORD, LPPROCESS_INFORMATION) -> BOOL,
) -> BOOL {
    // SAFETY: `PROCESS_INFORMATION` is a plain C struct of handles and DWORDs.
    let mut raw_pi: PROCESS_INFORMATION = unsafe { std::mem::zeroed() };
    if create_suspended(dw_creation_flags | CREATE_SUSPENDED, &raw mut raw_pi) == FALSE {
        return FALSE;
    }

    // SAFETY: `create_suspended` succeeded and initialized `raw_pi` with
    // uniquely owned handles.
    let child = unsafe { PendingChild::from_raw(raw_pi) };
    // SAFETY: accessing the global client initialized during DLL_PROCESS_ATTACH.
    let client = unsafe { global_client() };

    let process_handle = child.process_handle();
    let borrowed_process = child.borrowed_process_handle();
    let prepared = unsupported_process_machine(borrowed_process).map_or_else(
        || {
            let name = match DllImportName::new_in(
                client.dll_path(),
                borrowed_process,
                fspy_os::pooled_bump(),
            ) {
                Ok(name) => name,
                Err(error) => {
                    // Injecting a name that the child can't load would keep it
                    // from starting.
                    client.report_loss(TrackingLoss::PreloadAliasFailed {
                        dll_path: client.dll_path(),
                        error: error.raw_os_error(),
                    });
                    return true;
                }
            };
            let mut name = name.as_c_str().as_ptr().cast::<c_char>();
            // SAFETY: `process_handle` is a valid handle to the suspended child
            // and `name` points to a valid NUL-terminated ANSI string.
            let updated = unsafe { DetourUpdateProcessWithDll(process_handle, &raw mut name, 1) };
            // SAFETY: `process_handle` is a valid handle to the suspended child.
            updated != FALSE && unsafe { client.prepare_child_process(process_handle) } != FALSE
        },
        |machine| {
            // Publish-before-act: report the loss before resuming the untracked
            // child so the receiver cannot miss it if the root task exits soon
            // after the child finishes.
            let bump = fspy_os::pooled_bump();
            let program = query_process_image_name_in(borrowed_process, &bump)
                .ok()
                .filter(|path| !path.as_units().is_empty())
                .and_then(|path| IpcStr::from_wide_in(path.as_units(), &bump).ok());
            client.report_loss(TrackingLoss::UnsupportedProcessArchitecture {
                program: program.as_deref(),
                machine,
            });
            true
        },
    );

    if !prepared {
        return FALSE;
    }

    if dw_creation_flags & CREATE_SUSPENDED == 0 {
        // SAFETY: `child.thread_handle()` is the primary thread of the suspended child.
        if unsafe { ResumeThread(child.thread_handle()) } == u32::MAX {
            return FALSE;
        }
    }

    // SAFETY: caller guarantees `lp_process_information` is null or writable.
    unsafe { child.commit(lp_process_information) };
    TRUE
}

static DETOUR_CREATE_PROCESS_W: Detour<
    unsafe extern "system" fn(
        LPCWSTR,
        LPWSTR,
        LPSECURITY_ATTRIBUTES,
        LPSECURITY_ATTRIBUTES,
        BOOL,
        DWORD,
        LPVOID,
        LPCWSTR,
        LPSTARTUPINFOW,
        LPPROCESS_INFORMATION,
    ) -> i32,
> =
    // SAFETY: initializing Detour with the real CreateProcessW function pointer and our replacement
    unsafe {
        Detour::new(c"CreateProcessW", CreateProcessW, {
            unsafe extern "system" fn new_fn(
                lp_application_name: LPCWSTR,
                lp_command_line: LPWSTR,
                lp_process_attributes: LPSECURITY_ATTRIBUTES,
                lp_thread_attributes: LPSECURITY_ATTRIBUTES,
                b_inherit_handles: BOOL,
                dw_creation_flags: DWORD,
                lp_environment: LPVOID,
                lp_current_directory: LPCWSTR,
                lp_startup_info: LPSTARTUPINFOW,
                lp_process_information: LPPROCESS_INFORMATION,
            ) -> BOOL {
                let Some(_hook_guard) = HookGuard::new() else {
                    // Detect re-entrance and avoid double hooking
                    // SAFETY: calling original CreateProcessW with all original arguments
                    return unsafe {
                        (DETOUR_CREATE_PROCESS_W.real())(
                            lp_application_name,
                            lp_command_line,
                            lp_process_attributes,
                            lp_thread_attributes,
                            b_inherit_handles,
                            dw_creation_flags,
                            lp_environment,
                            lp_current_directory,
                            lp_startup_info,
                            lp_process_information,
                        )
                    };
                };

                // SAFETY: forwarding caller's arguments to `create_process_with_tracking`
                unsafe {
                    create_process_with_tracking(
                        dw_creation_flags,
                        lp_process_information,
                        |flags, pi| {
                            (DETOUR_CREATE_PROCESS_W.real())(
                                lp_application_name,
                                lp_command_line,
                                lp_process_attributes,
                                lp_thread_attributes,
                                b_inherit_handles,
                                flags,
                                lp_environment,
                                lp_current_directory,
                                lp_startup_info,
                                pi,
                            )
                        },
                    )
                }
            }
            new_fn
        })
    };

static DETOUR_CREATE_PROCESS_A: Detour<
    unsafe extern "system" fn(
        LPCSTR,
        LPSTR,
        LPSECURITY_ATTRIBUTES,
        LPSECURITY_ATTRIBUTES,
        BOOL,
        DWORD,
        LPVOID,
        LPCSTR,
        LPSTARTUPINFOA,
        LPPROCESS_INFORMATION,
    ) -> i32,
> =
    // SAFETY: initializing Detour with the real CreateProcessA function pointer and our replacement
    unsafe {
        Detour::new(c"CreateProcessA", CreateProcessA, {
            unsafe extern "system" fn new_fn(
                lp_application_name: LPCSTR,
                lp_command_line: LPSTR,
                lp_process_attributes: LPSECURITY_ATTRIBUTES,
                lp_thread_attributes: LPSECURITY_ATTRIBUTES,
                b_inherit_handles: BOOL,
                dw_creation_flags: DWORD,
                lp_environment: LPVOID,
                lp_current_directory: LPCSTR,
                lp_startup_info: LPSTARTUPINFOA,
                lp_process_information: LPPROCESS_INFORMATION,
            ) -> BOOL {
                let Some(_hook_guard) = HookGuard::new() else {
                    // Detect re-entrance and avoid double hooking
                    // SAFETY: calling original CreateProcessA with all original arguments
                    return unsafe {
                        (DETOUR_CREATE_PROCESS_A.real())(
                            lp_application_name,
                            lp_command_line,
                            lp_process_attributes,
                            lp_thread_attributes,
                            b_inherit_handles,
                            dw_creation_flags,
                            lp_environment,
                            lp_current_directory,
                            lp_startup_info,
                            lp_process_information,
                        )
                    };
                };

                // SAFETY: forwarding caller's arguments to `create_process_with_tracking`
                unsafe {
                    create_process_with_tracking(
                        dw_creation_flags,
                        lp_process_information,
                        |flags, pi| {
                            (DETOUR_CREATE_PROCESS_A.real())(
                                lp_application_name,
                                lp_command_line,
                                lp_process_attributes,
                                lp_thread_attributes,
                                b_inherit_handles,
                                flags,
                                lp_environment,
                                lp_current_directory,
                                lp_startup_info,
                                pi,
                            )
                        },
                    )
                }
            }
            new_fn
        })
    };
pub const DETOURS: &[DetourAny] =
    &[DETOUR_CREATE_PROCESS_W.as_any(), DETOUR_CREATE_PROCESS_A.as_any()];
