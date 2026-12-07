use std::{
    ffi::{CStr, c_char},
    io,
    os::windows::{
        ffi::OsStrExt,
        io::{AsRawHandle, BorrowedHandle},
    },
    sync::Arc,
};

use fspy_detours_sys::{DetourCopyPayloadToProcess, DetourUpdateProcessWithDll};
use fspy_shared::{
    ipc::{PathAccess, access_channel},
    windows::{PAYLOAD_ID, Payload},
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
    ChildTermination, TrackedChild, UntrackedReason, command::Command, error::SpawnError,
    ipc::ChannelAccesses,
};

const INTERPOSE_CDYLIB: Artifact =
    artifact!("fspy_preload", "CARGO_CDYLIB_FILE_FSPY_PRELOAD_WINDOWS");

pub struct PathAccessIterable {
    ipc_accesses: ChannelAccesses,
}

impl PathAccessIterable {
    /// Iterates over the path accesses in the order they were made.
    ///
    /// Accesses made at the same time by different threads or processes
    /// appear in an unspecified order relative to each other.
    pub fn iter(&self) -> impl Iterator<Item = PathAccess<'_>> {
        self.ipc_accesses.iter_path_accesses()
    }
}

// pub struct TracedProcess {
//     pub child: Child,
//     pub path_access_stream: PathAccessIter,
// }

#[derive(Debug, Clone)]
pub struct SpyImpl {
    /// Materialized interpose DLL path, or `None` when nested inside an active
    /// outer `fspy` tracker (in which case spawns run untracked so the outer
    /// tracker captures the subtree).
    ansi_dll_path_with_nul: Option<Arc<CStr>>,
}

impl SpyImpl {
    /// Initialize the fs access spy by writing the interpose DLL on disk, in the
    /// current user's own `vp_run` folder in the system temp dir.
    pub fn init() -> io::Result<Self> {
        if crate::nested::is_nested() {
            tracing::debug!(
                "nested inside an active fspy tracker; delegating tracking to outer tracker"
            );
            return Ok(Self { ansi_dll_path_with_nul: None });
        }

        let dll_path = INTERPOSE_CDYLIB.materialize().suffix(".dll").at_user_temp_dir("vp_run")?;

        let wide_dll_path = dll_path.as_os_str().encode_wide().collect::<Vec<u16>>();
        let mut ansi_dll_path =
            winsafe::WideCharToMultiByte(CP::ACP, WC::NoValue, &wide_dll_path, None, None)
                .map_err(|err| io::Error::from_raw_os_error(err.raw().cast_signed()))?;

        ansi_dll_path.push(0);

        // SAFETY: we just pushed a NUL byte, so the slice is NUL-terminated
        let ansi_dll_path_with_nul =
            unsafe { CStr::from_bytes_with_nul_unchecked(ansi_dll_path.as_slice()) };
        Ok(Self { ansi_dll_path_with_nul: Some(ansi_dll_path_with_nul.into()) })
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
        let Some(ansi_dll_path_with_nul) = &self.ansi_dll_path_with_nul else {
            let mut command = command.into_tokio_command();
            let mut child = command.spawn().map_err(SpawnError::OsSpawn)?;
            // Duplicate the process handle before the child is moved into the background
            // task so it stays valid after Tokio closes its copy when the process exits.
            // SAFETY: the child owns this handle and is not waited on during this borrow.
            let process = unsafe { BorrowedHandle::borrow_raw(child.raw_handle().unwrap()) };
            let process_handle = match process.try_clone_to_owned() {
                Ok(handle) => handle,
                Err(err) => {
                    let _ = child.start_kill();
                    return Err(SpawnError::OsSpawn(err));
                }
            };
            return Ok(TrackedChild {
                stdin: child.stdin.take(),
                stdout: child.stdout.take(),
                stderr: child.stderr.take(),
                process_handle,
                wait_handle: tokio::spawn(async move {
                    let status = tokio::select! {
                        status = child.wait() => status?,
                        () = cancellation_token.cancelled() => {
                            child.start_kill()?;
                            child.wait().await?
                        }
                    };
                    io::Result::Ok(ChildTermination {
                        status,
                        path_accesses: Err(UntrackedReason::Nested),
                    })
                })
                .map(|f| f?)
                .boxed(),
            });
        };
        command.env("FSPY", "1");

        let receiver = access_channel(crate::ipc::shm_capacity(), allocator_api2::alloc::Global)
            .map_err(SpawnError::ChannelCreation)?;

        let payload = Payload {
            channel_conf: receiver.conf(),
            ansi_dll_path_with_nul: ansi_dll_path_with_nul.to_bytes(),
        };
        let payload_bytes = wincode::serialize(&payload).unwrap();
        let payload_len = payload_bytes.len().try_into().unwrap();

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
            let mut dll_paths = ansi_dll_path_with_nul.as_ptr().cast::<c_char>();
            // SAFETY: raw_process is a valid handle to the suspended child process,
            // dll_paths points to a valid null-terminated ANSI string.
            let success = unsafe { DetourUpdateProcessWithDll(raw_process, &raw mut dll_paths, 1) };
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
                let path_accesses = ChannelAccesses::try_from(receiver)
                    .map(|ipc_accesses| PathAccessIterable { ipc_accesses })
                    .map_err(UntrackedReason::from);

                io::Result::Ok(ChildTermination { status, path_accesses })
            })
            .map(|f| f?) // flatten JoinError and io::Result
            .boxed(),
        })
    }
}
