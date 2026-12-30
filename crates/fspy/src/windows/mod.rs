use std::{
    alloc::Global, ffi::c_char, io, os::windows::ffi::OsStrExt as _, path::PathBuf, sync::Arc,
};

use fspy_artifact::{Artifact, artifact};
use fspy_detours_sys::{
    DetourCopyPayloadToProcess, DetourFindPayloadEx, DetourUpdateProcessWithDll,
};
use fspy_os::query_process_image_name_in;
use fspy_protocol::{
    access::{AccessSender, IpcStr, TrackingLoss},
    windows::{DllImportName, PAYLOAD_ID, Payload, unsupported_process_machine},
};
use ntapi::{ntpsapi::NtResumeProcess, ntrtl::RtlNtStatusToDosError};
use omnipath::windows::WinPathExt as _;
use tokio::process::Child;
use winapi::{
    shared::{
        minwindef::{MAX_PATH, TRUE},
        ntdef::NT_SUCCESS,
    },
    um::{winbase::CREATE_SUSPENDED, winnt::HANDLE},
};

use crate::{Tracker, command::Command, error::SpawnError};

/// Returns whether the current process is already traced by an outer fspy
/// session via Detours payload injection.
pub fn is_traced_by_outer_fspy() -> bool {
    // SAFETY: `PAYLOAD_ID` is a static GUID and `pcbData` is optional (`_Out_opt_`).
    unsafe { !DetourFindPayloadEx(&PAYLOAD_ID, std::ptr::null_mut()).is_null() }
}

const INTERPOSE_CDYLIB: Artifact =
    artifact!("fspy_preload.dll", "CARGO_CDYLIB_FILE_FSPY_PRELOAD_WINDOWS");

#[derive(Debug, Clone)]
pub struct SpyImpl {
    dll_path: Arc<IpcStr>,
}

impl SpyImpl {
    /// Initialize the fs access spy with the path of the interpose DLL on disk.
    pub fn init() -> io::Result<Self> {
        Self::with_dll(INTERPOSE_CDYLIB.path("fspy")?)
    }

    fn with_dll(dll_path: PathBuf) -> io::Result<Self> {
        // Tracked processes use this path from any directory.
        let mut dll_path = std::path::absolute(dll_path)?;
        // Lifting the limit for other paths takes an opt-in of both the system
        // and the program, which tracked processes can't count on. A shorter
        // path stays as it is, since processes may import it directly.
        if dll_path.as_os_str().encode_wide().count() >= MAX_PATH {
            dll_path = dll_path.to_verbatim()?;
        }
        Ok(Self { dll_path: Box::<IpcStr>::from(dll_path).into() })
    }

    pub(crate) fn spawn(
        &self,
        mut command: Command,
        tracker: Tracker,
        sender: AccessSender,
    ) -> Result<(Child, Tracker), SpawnError> {
        command.env("FSPY", "1");

        let mut command = command.into_tokio_command();
        command.creation_flags(CREATE_SUSPENDED);
        let mut child = command.spawn().map_err(SpawnError::OsSpawn)?;

        let preparation = (|| {
            let raw_process =
                child.raw_handle().expect("a child that was just spawned has a process handle");
            // SAFETY: the child owns this valid process handle, and nothing
            // waits on the child while it is borrowed here.
            let borrowed_process = unsafe { fspy_os::BorrowedHandle::borrow_raw(raw_process) };
            let raw_process = raw_process.cast::<winapi::ctypes::c_void>();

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
                match DllImportName::new_in(&self.dll_path, borrowed_process, Global) {
                    Ok(name) => {
                        let payload =
                            Payload { channel_conf: tracker.conf(), dll_path: &self.dll_path };
                        let payload = wincode::serialize(&payload).unwrap();
                        inject(raw_process, &name, &payload).map_err(SpawnError::Injection)?;
                    }
                    // Injecting a name that the process can't load would keep
                    // it from starting.
                    Err(error) => sender.report_loss(&TrackingLoss::PreloadAliasFailed {
                        dll_path: &self.dll_path,
                        error: error.raw_os_error(),
                    }),
                }
            }

            // Resume using the process handle: tokio's `Child` does not expose the main thread handle.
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
            let _ = child.start_kill();
            return Err(err);
        }
        Ok((child, tracker))
    }
}

/// Makes the suspended `process` import the DLL by `name`, and gives it
/// `payload`, a serialized [`Payload`].
fn inject(process: HANDLE, name: &DllImportName, payload: &[u8]) -> io::Result<()> {
    let payload_len = payload.len().try_into().unwrap();

    let mut name = name.as_c_str().as_ptr().cast::<c_char>();
    // SAFETY: `process` is a valid handle to the suspended child process, and
    // `name` points to a valid NUL-terminated ANSI string.
    if unsafe { DetourUpdateProcessWithDll(process, &raw mut name, 1) } != TRUE {
        return Err(io::Error::last_os_error());
    }

    // SAFETY: `process` is valid, `PAYLOAD_ID` is a static GUID, and
    // `payload` is a valid buffer with the correct length.
    let copied = unsafe {
        DetourCopyPayloadToProcess(process, &PAYLOAD_ID, payload.as_ptr().cast(), payload_len)
    };
    if copied != TRUE {
        return Err(io::Error::last_os_error());
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use std::{
        alloc::Global,
        fs,
        os::windows::{io::AsRawHandle as _, process::CommandExt as _},
        path::PathBuf,
        process::{self, Stdio},
    };

    use fspy_os::{BorrowedHandle, no_global_alloc::GLOBAL_ALLOCATOR_USED};
    use fspy_protocol::{access::PathAccess, windows::DllImportName};
    use ntapi::ntpsapi::NtResumeProcess;
    use winapi::{shared::ntdef::NT_SUCCESS, um::winbase::CREATE_SUSPENDED};

    use super::{INTERPOSE_CDYLIB, MAX_PATH, SpyImpl, inject};
    use crate::{Command, Tracker};

    #[test]
    fn only_a_dll_path_over_the_limit_becomes_verbatim() {
        let dll_path = |len: usize| {
            let path = format!(r"C:\{}", "a".repeat(len - 3));
            let spy = SpyImpl::with_dll(path.clone().into()).unwrap();
            (path, spy.dll_path.to_os_string().into_string().unwrap())
        };
        let (path, stored) = dll_path(MAX_PATH - 1);
        assert_eq!(stored, path);
        let (path, stored) = dll_path(MAX_PATH);
        assert_eq!(stored, format!(r"\\?\{path}"));
    }

    /// The DLL doesn't link `std`, so its panic handler is fspy's own.
    #[test]
    fn preload_panic_prints_its_message_and_aborts() {
        let dll_path = SpyImpl::init().unwrap().dll_path;
        // Any program: it aborts while it loads the DLL.
        let child = process::Command::new(std::env::current_exe().unwrap())
            .arg("--list")
            .creation_flags(CREATE_SUSPENDED)
            .stdout(Stdio::null())
            .stderr(Stdio::piped())
            .spawn()
            .unwrap();
        let process = child.as_raw_handle();
        // SAFETY: `child` keeps the handle open.
        let borrowed_process = unsafe { BorrowedHandle::borrow_raw(process) };
        let name = DllImportName::new_in(&dll_path, borrowed_process, Global).unwrap();
        inject(process.cast(), &name, b"invalid").unwrap();
        // SAFETY: `child` keeps the handle open.
        assert!(NT_SUCCESS(unsafe { NtResumeProcess(process.cast()) }));

        let output = child.wait_with_output().unwrap();
        let stderr = String::from_utf8(output.stderr).unwrap();
        // STATUS_FAIL_FAST_EXCEPTION
        assert_eq!(output.status.code(), Some(0xC000_0602_u32.cast_signed()), "{stderr}");
        assert!(
            stderr.contains("the payload that fspy gave this process is invalid"),
            "unexpected stderr: {stderr}"
        );
    }

    /// The linker keeps the message only if code that can run uses the global
    /// allocator.
    #[test]
    fn preload_does_not_use_the_global_allocator() {
        let preload = fs::read(INTERPOSE_CDYLIB.path("fspy").unwrap()).unwrap();
        let contains = |message: &str| {
            preload.windows(message.len()).any(|window| window == message.as_bytes())
        };
        assert!(
            !contains(GLOBAL_ALLOCATOR_USED),
            "the preload uses the global allocator: allocate in `fspy_os::pooled_bump` instead"
        );
        // The messages of panics that can happen are found.
        assert!(contains("the payload that fspy gave this process is invalid"));
    }

    /// Processes load the DLL from any path, and so do the ones they start.
    #[tokio::test]
    async fn dll_path_can_be_non_ascii_or_long() {
        let system_root = PathBuf::from(std::env::var_os("SystemRoot").unwrap());
        let cmd = system_root.join(r"System32\cmd.exe");
        let long = ["d".repeat(150), "e".repeat(150)].join(r"\");
        let original = INTERPOSE_CDYLIB.path("fspy").unwrap();
        // No ANSI code page other than UTF-8 has all of these letters.
        for dir in ["Jos\u{e9}", "\u{9879}\u{76ee}-\u{5d0}\u{e01}", &long] {
            let temp = tempfile::tempdir().unwrap();
            let dir = temp.path().join(dir);
            fs::create_dir_all(&dir).unwrap();
            let dll = dir.join("fspy_preload.dll");
            fs::copy(&original, &dll).unwrap();
            let file = temp.path().join("read-by-grandchild.txt");
            fs::write(&file, "hello").unwrap();

            let mut command = Command::new(&cmd);
            command
                .envs(std::env::vars_os())
                .args(["/d", "/c"])
                .arg(&cmd)
                .args(["/d", "/c", "type"])
                .arg(&file)
                .stdout(Stdio::null());
            let tracker = Tracker::new(1 << 30).unwrap();
            let sender = tracker.sender().unwrap();
            let (mut child, tracker) =
                SpyImpl::with_dll(dll).unwrap().spawn(command, tracker, sender).unwrap();
            let status = child.wait().await.unwrap();
            assert!(status.success(), "{}: {status}", dir.display());

            let accesses = tracker.finish().unwrap();
            assert!(
                accesses.iter().any(|access| {
                    matches!(access, PathAccess::Read(path)
                        if path.to_path().file_name() == file.file_name())
                }),
                "{}",
                dir.display()
            );
        }
    }
}
