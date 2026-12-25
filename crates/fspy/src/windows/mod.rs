use std::{
    alloc::Global,
    ffi::{CStr, c_char},
    io,
    os::windows::{ffi::OsStrExt, io::AsRawHandle as _, process::CommandExt as _},
    process,
    sync::Arc,
};

use fspy_artifact::{Artifact, artifact};
use fspy_detours_sys::{
    DetourCopyPayloadToProcess, DetourFindPayloadEx, DetourUpdateProcessWithDll,
};
use fspy_os::query_process_image_name_in;
use fspy_protocol::{
    access::{AccessSender, IpcStr, TrackingLoss},
    windows::{PAYLOAD_ID, Payload, unsupported_process_machine},
};
use ntapi::{ntpsapi::NtResumeProcess, ntrtl::RtlNtStatusToDosError};
use winapi::{
    shared::{minwindef::TRUE, ntdef::NT_SUCCESS},
    um::{processthreadsapi::TerminateProcess, winbase::CREATE_SUSPENDED},
};
use winsafe::co::{CP, WC};

use crate::{ChildProcess, Command, Tracker, error::SpawnError};

/// Returns whether the current process is already traced by an outer fspy
/// session via Detours payload injection.
pub fn is_traced_by_outer_fspy() -> bool {
    // SAFETY: `PAYLOAD_ID` is a static GUID and `pcbData` is optional (`_Out_opt_`).
    unsafe { !DetourFindPayloadEx(&PAYLOAD_ID, std::ptr::null_mut()).is_null() }
}

const INTERPOSE_CDYLIB: Artifact =
    artifact!("fspy_preload", "CARGO_CDYLIB_FILE_FSPY_PRELOAD_WINDOWS");

#[derive(Debug, Clone)]
pub struct SpyImpl {
    ansi_dll_path_with_nul: Arc<CStr>,
}

impl SpyImpl {
    /// Initialize the fs access spy by writing the interpose DLL on disk, in the
    /// current user's own `fspy` folder in the system temp dir.
    pub fn init() -> io::Result<Self> {
        let dll_path = INTERPOSE_CDYLIB.materialize().suffix(".dll").at_user_temp_dir("fspy")?;

        let wide_dll_path = dll_path.as_os_str().encode_wide().collect::<Vec<u16>>();
        let mut ansi_dll_path =
            winsafe::WideCharToMultiByte(CP::ACP, WC::NoValue, &wide_dll_path, None, None)
                .map_err(|err| io::Error::from_raw_os_error(err.raw().cast_signed()))?;

        ansi_dll_path.push(0);

        // SAFETY: we just pushed a NUL byte, so the slice is NUL-terminated
        let ansi_dll_path_with_nul =
            unsafe { CStr::from_bytes_with_nul_unchecked(ansi_dll_path.as_slice()) };
        Ok(Self { ansi_dll_path_with_nul: ansi_dll_path_with_nul.into() })
    }

    pub(crate) fn spawn<C: ChildProcess>(
        &self,
        mut command: Command,
        tracker: &Tracker,
        sender: AccessSender,
        spawn: impl FnOnce(process::Command) -> io::Result<C>,
    ) -> Result<C, SpawnError> {
        let ansi_dll_path_with_nul = &self.ansi_dll_path_with_nul;
        command.env("FSPY", "1");

        let mut command = command.into_std_command();
        command.creation_flags(CREATE_SUSPENDED);
        let child = spawn(command).map_err(SpawnError::OsSpawn)?;

        let process_handle = child.process_handle();
        let raw_process = process_handle.as_raw_handle().cast::<winapi::ctypes::c_void>();
        let preparation = (|| {
            // SAFETY: `process_handle` keeps the handle open.
            let borrowed_process =
                unsafe { fspy_os::BorrowedHandle::borrow_raw(process_handle.as_raw_handle()) };

            // Skip DLL injection when the spawned process uses a different
            // architecture (e.g. a 32-bit x86 binary on 64-bit Windows):
            // resume it untracked instead of failing the spawn, reporting the
            // loss in the channel first, as the preload DLL does for the
            // processes it spawns.
            if let Some(machine) = unsupported_process_machine(borrowed_process) {
                let program = query_process_image_name_in(borrowed_process, Global)
                    .ok()
                    .filter(|path| !path.as_units().is_empty())
                    .and_then(|path| IpcStr::from_wide_in(path.as_units(), Global).ok());
                sender.report_loss(&TrackingLoss::UnsupportedProcessArchitecture {
                    program: program.as_deref(),
                    machine,
                });
            } else {
                let payload = Payload {
                    channel_conf: tracker.conf(),
                    ansi_dll_path_with_nul: ansi_dll_path_with_nul.to_bytes_with_nul(),
                };
                let payload_bytes = wincode::serialize(&payload).unwrap();
                let payload_len = payload_bytes.len().try_into().unwrap();

                let mut dll_paths = ansi_dll_path_with_nul.as_ptr().cast::<c_char>();
                // SAFETY: raw_process is a valid handle to the suspended child process,
                // which `ChildProcess` promises is not this one, and dll_paths points to a
                // valid null-terminated ANSI string.
                let success =
                    unsafe { DetourUpdateProcessWithDll(raw_process, &raw mut dll_paths, 1) };
                if success != TRUE {
                    return Err(SpawnError::Injection(io::Error::last_os_error()));
                }

                // SAFETY: raw_process is valid, PAYLOAD_ID is a static GUID,
                // payload_bytes is a valid buffer with the correct length.
                let success = unsafe {
                    DetourCopyPayloadToProcess(
                        raw_process,
                        &PAYLOAD_ID,
                        payload_bytes.as_ptr().cast(),
                        payload_len,
                    )
                };
                if success != TRUE {
                    return Err(SpawnError::Injection(io::Error::last_os_error()));
                }
            }

            // Resume using the process handle: `ChildProcess` does not expose the main
            // thread handle, which tokio's `Child` lacks.
            // SAFETY: raw_process is a valid child process handle with PROCESS_SUSPEND_RESUME access.
            let status = unsafe { NtResumeProcess(raw_process) };
            if !NT_SUCCESS(status) {
                // SAFETY: RtlNtStatusToDosError accepts any NTSTATUS value. Native APIs
                // return their status directly; GetLastError would report a stale error.
                let error = unsafe { RtlNtStatusToDosError(status) };
                return Err(SpawnError::Injection(io::Error::from_raw_os_error(
                    error.cast_signed(),
                )));
            }

            Ok(())
        })();
        drop(sender);

        if let Err(err) = preparation {
            // Do not leave a suspended process behind if tracking initialization fails.
            // SAFETY: raw_process is a valid child process handle.
            unsafe { TerminateProcess(raw_process, 1) };
            return Err(err);
        }
        Ok(child)
    }
}
