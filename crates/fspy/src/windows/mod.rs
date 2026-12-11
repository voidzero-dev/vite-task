use std::{
    ffi::{CStr, c_char},
    io,
    os::windows::{
        ffi::OsStrExt,
        io::{AsRawHandle, BorrowedHandle},
    },
    sync::Arc,
};

use allocator_api2::alloc::Global;
use fspy_detours_sys::{
    DetourCopyPayloadToProcess, DetourFindPayloadEx, DetourUpdateProcessWithDll,
};
use fspy_nostd_alloc::query_process_image_name_in;
use fspy_shared::{
    ipc::{IpcStr, TrackingLoss, access_channel},
    windows::{PAYLOAD_ID, Payload, unsupported_process_machine},
};
use futures_util::FutureExt;
use ntapi::{ntpsapi::NtResumeProcess, ntrtl::RtlNtStatusToDosError};
use tokio_util::sync::CancellationToken;
use vt_materialized_artifact::{Artifact, artifact};
use winapi::{
    shared::{minwindef::TRUE, ntdef::NT_SUCCESS},
    um::winbase::CREATE_SUSPENDED,
};
use winsafe::co::{CP, WC};

use crate::{
    ChildTermination, PathAccessIterable, TrackedChild, command::Command, error::SpawnError,
};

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
    /// current user's own `vp_run` folder in the system temp dir.
    pub fn init() -> io::Result<Self> {
        let dll_path = INTERPOSE_CDYLIB.materialize().suffix(".dll").at_user_temp_dir("vp_run")?;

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

    pub(crate) fn spawn(
        &self,
        command: Command,
        cancellation_token: CancellationToken,
    ) -> std::future::Ready<Result<TrackedChild, SpawnError>> {
        std::future::ready(self.spawn_inner(command, cancellation_token))
    }

    fn spawn_inner(
        &self,
        mut command: Command,
        cancellation_token: CancellationToken,
    ) -> Result<TrackedChild, SpawnError> {
        let ansi_dll_path_with_nul = &self.ansi_dll_path_with_nul;
        let receiver = access_channel(crate::ipc::shm_capacity(), Global)
            .map_err(SpawnError::ChannelCreation)?;
        command.env("FSPY", "1");

        let mut command = command.into_tokio_command();
        command.creation_flags(CREATE_SUSPENDED);
        let mut child = command.spawn().map_err(SpawnError::OsSpawn)?;

        let preparation = (|| {
            // Duplicate the process handle before the child is moved into the background
            // task so it stays valid after Tokio closes its copy when the process exits.
            // SAFETY: the child owns this handle and is not waited on during this borrow.
            let process = unsafe { BorrowedHandle::borrow_raw(child.raw_handle().unwrap()) };
            let process_handle = process.try_clone_to_owned().map_err(SpawnError::OsSpawn)?;
            let raw_process = process_handle.as_raw_handle().cast::<winapi::ctypes::c_void>();
            // SAFETY: `process_handle` owns this valid process handle for the
            // duration of the closure.
            let borrowed_process =
                unsafe { fspy_nostd::BorrowedHandle::borrow_raw(process_handle.as_raw_handle()) };

            // Skip DLL injection when the spawned process uses a different
            // architecture (e.g. a 32-bit x86 binary on 64-bit Windows):
            // resume it untracked instead of failing the spawn, reporting the
            // loss in the channel first, as the preload DLL does for the
            // processes it spawns.
            if let Some(machine) = unsupported_process_machine(borrowed_process) {
                let image_name = query_process_image_name_in(borrowed_process, Global)
                    .ok()
                    .filter(|path| !path.as_units().is_empty());
                let program =
                    image_name.as_ref().map(|path| IpcStr::from_os_c_str(path.as_c_str()));
                receiver.sender().map_err(SpawnError::ChannelCreation)?.report_loss(
                    &TrackingLoss::UnsupportedProcessArchitecture { program, machine },
                );
            } else {
                let payload = Payload {
                    channel_conf: receiver.conf(),
                    ansi_dll_path_with_nul: ansi_dll_path_with_nul.to_bytes(),
                };
                let payload_bytes = wincode::serialize(&payload).unwrap();
                let payload_len = payload_bytes.len().try_into().unwrap();

                let mut dll_paths = ansi_dll_path_with_nul.as_ptr().cast::<c_char>();
                // SAFETY: raw_process is a valid handle to the suspended child process,
                // dll_paths points to a valid null-terminated ANSI string.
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

            // Resume using the process handle, without the nightly main-thread handle API.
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

            Ok(process_handle)
        })();

        let process_handle = preparation.inspect_err(|_| {
            // Do not leave a suspended process behind if tracking initialization fails.
            let _ = child.start_kill();
        })?;

        Ok(TrackedChild {
            stdin: child.stdin.take(),
            stdout: child.stdout.take(),
            stderr: child.stderr.take(),
            process_handle,
            // Keep polling for the child to exit in the background even if `wait_handle` is not awaited,
            // because we need to stop the supervisor and close the channel as soon as the child exits.
            wait_handle: tokio::spawn(async move {
                let status = tokio::select! {
                    status = child.wait() => status?,
                    () = cancellation_token.cancelled() => {
                        child.start_kill()?;
                        child.wait().await?
                    }
                };
                // Close the ipc channel after the child has exited.
                // We are not interested in path accesses from descendants after the main child has exited.
                let path_accesses = PathAccessIterable::try_from(receiver);

                io::Result::Ok(ChildTermination { status, path_accesses })
            })
            .map(|f| f?) // flatten JoinError and io::Result
            .boxed(),
        })
    }
}
