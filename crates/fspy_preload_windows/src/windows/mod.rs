pub(crate) mod client;
mod convert;
pub(crate) mod detour;
mod detours;
mod verbatim;
mod winapi_utils;

use std::slice;

use client::{Client, global_client, set_global_client};
use detours::DETOURS;
use fspy_detours_sys::{
    DetourFindPayloadEx, DetourIsHelperProcess, DetourRestoreAfterWith, DetourTransactionAbort,
    DetourTransactionBegin, DetourTransactionCommit, DetourUpdateThread,
};
use fspy_os::{current_process, query_process_image_name_in};
use fspy_protocol::{
    access::{IpcStr, TrackingLoss},
    windows::PAYLOAD_ID,
};
use winapi::{
    shared::minwindef::{BOOL, DWORD, FALSE, HINSTANCE, TRUE},
    um::{
        processthreadsapi::GetCurrentThread,
        winnt::{self},
    },
};
use winapi_utils::{ck, ck_long};
use winsafe::SetLastError;

use crate::windows::detour::AttachContext;

/// Installs every hook, or none if any step fails.
fn install_hooks() -> winsafe::SysResult<()> {
    let ctx = AttachContext::new().map_err(|error| {
        // SAFETY: every raw Windows error code is a valid `ERROR` value.
        unsafe { winsafe::co::ERROR::from_raw(error.raw_os_error()) }
    })?;

    let attach_all = || {
        // SAFETY: FFI call to begin a Detours transaction
        ck_long(unsafe { DetourTransactionBegin() })?;
        // SAFETY: FFI call to update the current thread in the Detours transaction
        ck_long(unsafe { DetourUpdateThread(GetCurrentThread().cast()) })?;

        for d in DETOURS {
            // SAFETY: attaching each detour within the active Detours transaction
            unsafe { d.attach(&ctx) }?;
        }
        Ok(())
    };
    if let Err(error) = attach_all() {
        // Nothing is patched before the commit, so this leaves no hook behind.
        // SAFETY: FFI call to abort the Detours transaction
        unsafe { DetourTransactionAbort() };
        return Err(error);
    }

    // SAFETY: FFI call to commit the Detours transaction
    ck_long(unsafe { DetourTransactionCommit() })
}

fn dll_main(_hinstance: HINSTANCE, reason: u32) -> winsafe::SysResult<()> {
    // SAFETY: FFI call to check if this is a Detours helper process
    if unsafe { DetourIsHelperProcess() } == TRUE {
        return Ok(());
    }

    // The hooks stay until the process ends: it imports this DLL, so nothing
    // unloads it earlier.
    if reason != winnt::DLL_PROCESS_ATTACH {
        return Ok(());
    }

    // SAFETY: FFI call to restore Detours state after DLL injection
    ck(unsafe { DetourRestoreAfterWith() })?;

    let mut payload_len: DWORD = 0;
    // SAFETY: FFI call to find the injected payload by GUID
    let payload_ptr =
        unsafe { DetourFindPayloadEx(&PAYLOAD_ID, &raw mut payload_len).cast::<u8>() };
    // SAFETY: creating a static slice from the payload pointer; lifetime is valid for process duration
    let payload_bytes = unsafe {
        slice::from_raw_parts::<'static, u8>(payload_ptr, payload_len.try_into().unwrap())
    };
    #[expect(
        clippy::disallowed_methods,
        reason = "runs when the DLL loads, not in an interception"
    )]
    let bump = fspy_os::pooled_bump();
    let client = Client::from_payload_bytes(payload_bytes, &bump);
    // SAFETY: setting the global client during single-threaded DLL_PROCESS_ATTACH
    unsafe { set_global_client(client) };

    if let Err(error) = install_hooks() {
        // Failing here would make Windows end the process. Let the program
        // run without hooks, and report that it does before it starts.
        let program = query_process_image_name_in(current_process(), &bump)
            .ok()
            .and_then(|path| IpcStr::from_wide_in(path.as_units(), &bump).ok());
        // SAFETY: the global client was set above
        unsafe { global_client() }.report_loss(TrackingLoss::HookInstallFailed {
            program: program.as_deref(),
            error: error.raw(),
        });
    }
    Ok(())
}

#[unsafe(no_mangle)]
extern "system" fn DllMain(hinstance: HINSTANCE, reason: u32, _: *mut std::ffi::c_void) -> BOOL {
    match dll_main(hinstance, reason) {
        Ok(()) => TRUE,
        Err(err) => {
            SetLastError(err);
            FALSE
        }
    }
}
