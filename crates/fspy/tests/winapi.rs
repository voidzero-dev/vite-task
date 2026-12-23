#![cfg(windows)]
mod test_utils;

use std::{ffi::OsStr, os::windows::ffi::OsStrExt, path::Path, ptr::null_mut};

use fspy::PathAccess;
use test_log::test;
use test_utils::assert_contains;
use winapi::um::processthreadsapi::{
    CreateProcessA, CreateProcessW, PROCESS_INFORMATION, STARTUPINFOA, STARTUPINFOW,
};

#[test(tokio::test)]
async fn create_process_a() -> anyhow::Result<()> {
    let accesses = track_fn!((), |(): ()| {
        // SAFETY: zeroing STARTUPINFOA is valid for the Windows API
        let mut si: STARTUPINFOA = unsafe { std::mem::zeroed() };
        // CreateProcess requires cb to identify the STARTUPINFO layout.
        si.cb = std::mem::size_of::<STARTUPINFOA>().try_into().unwrap();
        // SAFETY: zeroing PROCESS_INFORMATION is valid for the Windows API
        let mut pi: PROCESS_INFORMATION = unsafe { std::mem::zeroed() };
        // SAFETY: all pointers are valid or null_mut as required by CreateProcessA
        unsafe {
            CreateProcessA(
                c"C:\\fspy_test_not_exist_program.exe".as_ptr().cast(),
                null_mut(),
                null_mut(),
                null_mut(),
                0,
                0,
                null_mut(),
                null_mut(),
                &raw mut si,
                &raw mut pi,
            )
        };
    })
    .await?;
    assert_contains(&accesses, Path::new("C:\\fspy_test_not_exist_program.exe"), PathAccess::Read);

    Ok(())
}

#[test(tokio::test)]
async fn create_process_w() -> anyhow::Result<()> {
    let accesses = track_fn!((), |(): ()| {
        // SAFETY: zeroing STARTUPINFOW is valid for the Windows API
        let mut si: STARTUPINFOW = unsafe { std::mem::zeroed() };
        // CreateProcess requires cb to identify the STARTUPINFO layout.
        si.cb = std::mem::size_of::<STARTUPINFOW>().try_into().unwrap();
        // SAFETY: zeroing PROCESS_INFORMATION is valid for the Windows API
        let mut pi: PROCESS_INFORMATION = unsafe { std::mem::zeroed() };
        let program =
            OsStr::new("C:\\fspy_test_not_exist_program.exe\0").encode_wide().collect::<Vec<u16>>();
        // SAFETY: all pointers are valid or null_mut as required by CreateProcessW
        unsafe {
            CreateProcessW(
                program.as_ptr(),
                null_mut(),
                null_mut(),
                null_mut(),
                0,
                0,
                null_mut(),
                null_mut(),
                &raw mut si,
                &raw mut pi,
            )
        };
    })
    .await?;
    assert_contains(&accesses, Path::new("C:\\fspy_test_not_exist_program.exe"), PathAccess::Read);

    Ok(())
}

#[test(tokio::test)]
async fn rename_destination_relative_to_root_directory() -> anyhow::Result<()> {
    let tmp_dir = tempfile::tempdir()?;
    // The destination is recorded by the long name of the root directory's
    // handle, while `TEMP` may hold an 8.3 short name.
    let tmp_path = tmp_dir.path().canonicalize()?;
    std::fs::File::create(tmp_path.join("source"))?;
    let tmp_path_str = tmp_path.to_str().unwrap().to_owned();
    let accesses = track_fn!(tmp_path_str, |tmp_path_str: String| {
        use std::{
            fs::OpenOptions,
            mem::offset_of,
            os::windows::{fs::OpenOptionsExt as _, io::AsRawHandle as _},
        };

        use ntapi::ntioapi::{
            FILE_RENAME_INFORMATION, FileRenameInformation, IO_STATUS_BLOCK, NtSetInformationFile,
        };
        use winapi::um::{winbase::FILE_FLAG_BACKUP_SEMANTICS, winnt::DELETE};

        // Zig's and Bun's renames pass the destination's folder as
        // `RootDirectory` and the name relative to it.
        let tmp_dir = Path::new(&tmp_path_str);
        let root = OpenOptions::new()
            .read(true)
            .custom_flags(FILE_FLAG_BACKUP_SEMANTICS)
            .open(tmp_dir)
            .unwrap();
        let source = OpenOptions::new().access_mode(DELETE).open(tmp_dir.join("source")).unwrap();
        let name = OsStr::new("destination").encode_wide().collect::<Vec<u16>>();
        let name_offset = offset_of!(FILE_RENAME_INFORMATION, FileName);
        let name_bytes = name.len() * size_of::<u16>();
        let length = name_offset + name_bytes;
        let mut buffer = vec![0_u64; length.div_ceil(size_of::<u64>())];
        let info = buffer.as_mut_ptr().cast::<FILE_RENAME_INFORMATION>();
        // SAFETY: the zeroed buffer is aligned for the structure and holds its
        // fixed part and the name in its trailing array.
        unsafe {
            (*info).RootDirectory = root.as_raw_handle().cast();
            (*info).FileNameLength = name_bytes.try_into().unwrap();
            std::ptr::copy_nonoverlapping(
                name.as_ptr(),
                std::ptr::addr_of_mut!((*info).FileName).cast::<u16>(),
                name.len(),
            );
        }
        // SAFETY: zeroing IO_STATUS_BLOCK is valid for the NT API
        let mut io_status: IO_STATUS_BLOCK = unsafe { std::mem::zeroed() };
        // SAFETY: the source handle is open with `DELETE` access, and the
        // buffer is valid for `length` bytes
        let status = unsafe {
            NtSetInformationFile(
                source.as_raw_handle().cast(),
                &raw mut io_status,
                info.cast(),
                length.try_into().unwrap(),
                FileRenameInformation,
            )
        };
        assert_eq!(status, 0, "STATUS_SUCCESS");
    })
    .await?;
    assert_contains(&accesses, &tmp_path.join("destination"), PathAccess::RenameTarget);

    Ok(())
}

#[test(tokio::test)]
async fn rename_destination_bare_name_in_source_folder() -> anyhow::Result<()> {
    let tmp_dir = tempfile::tempdir()?;
    // The destination is recorded by the long name of the source's handle,
    // while `TEMP` may hold an 8.3 short name.
    let tmp_path = tmp_dir.path().canonicalize()?;
    std::fs::File::create(tmp_path.join("source"))?;
    let tmp_path_str = tmp_path.to_str().unwrap().to_owned();
    let accesses = track_fn!(tmp_path_str, |tmp_path_str: String| {
        use std::{
            fs::OpenOptions,
            mem::offset_of,
            os::windows::{fs::OpenOptionsExt as _, io::AsRawHandle as _},
        };

        use ntapi::ntioapi::{
            FILE_RENAME_INFORMATION, FileRenameInformation, IO_STATUS_BLOCK, NtSetInformationFile,
        };
        use winapi::um::winnt::DELETE;

        // With no `RootDirectory`, a name without a `\` renames the file
        // within its own folder.
        let tmp_dir = Path::new(&tmp_path_str);
        let source = OpenOptions::new().access_mode(DELETE).open(tmp_dir.join("source")).unwrap();
        let name = OsStr::new("destination").encode_wide().collect::<Vec<u16>>();
        let name_offset = offset_of!(FILE_RENAME_INFORMATION, FileName);
        let name_bytes = name.len() * size_of::<u16>();
        let length = name_offset + name_bytes;
        let mut buffer = vec![0_u64; length.div_ceil(size_of::<u64>())];
        let info = buffer.as_mut_ptr().cast::<FILE_RENAME_INFORMATION>();
        // SAFETY: the zeroed buffer is aligned for the structure and holds its
        // fixed part and the name in its trailing array; `RootDirectory` stays
        // null.
        unsafe {
            (*info).FileNameLength = name_bytes.try_into().unwrap();
            std::ptr::copy_nonoverlapping(
                name.as_ptr(),
                std::ptr::addr_of_mut!((*info).FileName).cast::<u16>(),
                name.len(),
            );
        }
        // SAFETY: zeroing IO_STATUS_BLOCK is valid for the NT API
        let mut io_status: IO_STATUS_BLOCK = unsafe { std::mem::zeroed() };
        // SAFETY: the source handle is open with `DELETE` access, and the
        // buffer is valid for `length` bytes
        let status = unsafe {
            NtSetInformationFile(
                source.as_raw_handle().cast(),
                &raw mut io_status,
                info.cast(),
                length.try_into().unwrap(),
                FileRenameInformation,
            )
        };
        assert_eq!(status, 0, "STATUS_SUCCESS");
    })
    .await?;
    assert_contains(&accesses, &tmp_path.join("destination"), PathAccess::RenameTarget);

    Ok(())
}

/// Returns the path to the 32-bit `cmd.exe` under `SysWOW64`.
fn syswow64_cmd_exe() -> std::path::PathBuf {
    let system_root = std::env::var_os("SystemRoot").unwrap_or_else(|| "C:\\Windows".into());
    std::path::PathBuf::from(system_root).join("SysWOW64").join("cmd.exe")
}

/// Asserts that `program` ends with `\SysWOW64\cmd.exe` (case-insensitively).
fn assert_is_syswow64_cmd(program: &Path) {
    let text = program.to_string_lossy();
    let suffix = r"\syswow64\cmd.exe";
    let matches = text
        .len()
        .checked_sub(suffix.len())
        .and_then(|start| text.get(start..))
        .is_some_and(|tail| tail.eq_ignore_ascii_case(suffix));
    assert!(matches, "unexpected program path: {}", program.display());
}

#[test(tokio::test)]
async fn spawn_32bit_child_via_create_process_w_reports_loss() -> anyhow::Result<()> {
    let cmd32 = syswow64_cmd_exe();
    assert!(cmd32.is_file(), "expected 32-bit cmd.exe at {}", cmd32.display());
    let cmd32_str = cmd32.to_str().unwrap().to_owned();

    let cmd = test_utils::command_for_fn!(cmd32_str, |cmd32_str: String| {
        let output = std::process::Command::new(&cmd32_str)
            .args(["/c", "echo from-32bit-w"])
            .output()
            .expect("failed to spawn 32-bit cmd.exe via CreateProcessW");
        assert!(
            output.status.success(),
            "32-bit cmd.exe failed: {}",
            String::from_utf8_lossy(&output.stderr)
        );
        let stdout = String::from_utf8_lossy(&output.stdout);
        assert!(stdout.contains("from-32bit-w"), "unexpected stdout: {stdout:?}");
    });

    let Err(fspy::TrackingIncomplete::UnsupportedProcessArchitecture { program, machine }) =
        test_utils::run_tracked(fspy::Command::from(cmd)).await?
    else {
        panic!("expected UnsupportedProcessArchitecture tracking loss");
    };
    assert_eq!(machine, 0x014c);
    let program = program.expect("expected 32-bit child executable path");
    assert_is_syswow64_cmd(&program);

    Ok(())
}

#[test(tokio::test)]
async fn spawn_32bit_child_via_create_process_a_reports_loss() -> anyhow::Result<()> {
    let cmd32 = syswow64_cmd_exe();
    assert!(cmd32.is_file(), "expected 32-bit cmd.exe at {}", cmd32.display());
    let cmd32_str = cmd32.to_str().unwrap().to_owned();

    let cmd = test_utils::command_for_fn!(cmd32_str, |cmd32_str: String| {
        use std::ffi::CString;

        use winapi::um::{
            handleapi::CloseHandle,
            processthreadsapi::{
                CreateProcessA, GetExitCodeProcess, PROCESS_INFORMATION, STARTUPINFOA,
            },
            synchapi::WaitForSingleObject,
            winbase::{INFINITE, WAIT_OBJECT_0},
        };

        let app = CString::new(cmd32_str).unwrap();
        let mut cmdline = CString::new("cmd.exe /c exit 0").unwrap().into_bytes_with_nul();
        // SAFETY: zeroing STARTUPINFOA and PROCESS_INFORMATION is valid for Win32.
        let mut si: STARTUPINFOA = unsafe { std::mem::zeroed() };
        si.cb = std::mem::size_of::<STARTUPINFOA>().try_into().unwrap();
        // SAFETY: zeroing PROCESS_INFORMATION is valid for Win32.
        let mut pi: PROCESS_INFORMATION = unsafe { std::mem::zeroed() };

        // SAFETY: all pointers are valid NUL-terminated strings or writable structs.
        let ok = unsafe {
            CreateProcessA(
                app.as_ptr(),
                cmdline.as_mut_ptr().cast(),
                null_mut(),
                null_mut(),
                0,
                0,
                null_mut(),
                null_mut(),
                &raw mut si,
                &raw mut pi,
            )
        };
        assert_ne!(ok, 0, "CreateProcessA failed: {}", std::io::Error::last_os_error());

        // SAFETY: `pi.hProcess` and `pi.hThread` are valid handles from `CreateProcessA`.
        unsafe {
            assert_eq!(WaitForSingleObject(pi.hProcess, INFINITE), WAIT_OBJECT_0);
            let mut exit_code = u32::MAX;
            assert_ne!(GetExitCodeProcess(pi.hProcess, &raw mut exit_code), 0);
            assert_eq!(exit_code, 0);
            CloseHandle(pi.hProcess);
            CloseHandle(pi.hThread);
        }
    });

    let Err(fspy::TrackingIncomplete::UnsupportedProcessArchitecture { program, machine }) =
        test_utils::run_tracked(fspy::Command::from(cmd)).await?
    else {
        panic!("expected UnsupportedProcessArchitecture tracking loss");
    };
    assert_eq!(machine, 0x014c);
    let program = program.expect("expected 32-bit child executable path");
    assert_is_syswow64_cmd(&program);

    Ok(())
}

#[test(tokio::test)]
async fn spawn_32bit_root_process_directly_reports_loss() -> anyhow::Result<()> {
    let cmd32 = syswow64_cmd_exe();
    assert!(cmd32.is_file(), "expected 32-bit cmd.exe at {}", cmd32.display());

    let mut cmd = fspy::Command::new(cmd32);
    cmd.args(["/c", "exit 0"]);
    let Err(fspy::TrackingIncomplete::UnsupportedProcessArchitecture { program, machine }) =
        test_utils::run_tracked(cmd).await?
    else {
        panic!("expected UnsupportedProcessArchitecture tracking loss");
    };
    assert_eq!(machine, 0x014c);
    let program = program.expect("expected 32-bit root executable path");
    assert_is_syswow64_cmd(&program);

    Ok(())
}

#[test(tokio::test)]
async fn create_process_w_suspended_same_arch_stays_suspended_and_tracks() -> anyhow::Result<()> {
    let tmp_dir = tempfile::tempdir()?;
    let tmp_path = tmp_dir.path().canonicalize()?;
    let target_file = tmp_path.join("read_by_suspended_child.txt");
    std::fs::write(&target_file, b"hello")?;

    let target_str = target_file.to_str().unwrap().to_owned();
    let grandchild = test_utils::command_for_fn!(target_str, |path: String| {
        let contents = std::fs::read(&path).expect("child failed to read target file");
        assert_eq!(contents, b"hello");
    });
    let app_str = grandchild.program.to_str().unwrap().to_owned();
    let cmdline_str = format!(
        "\"{app_str}\" {} {}",
        grandchild.args[0].to_str().unwrap(),
        grandchild.args[1].to_str().unwrap()
    );

    let child_args = (app_str, cmdline_str);

    let accesses = track_fn!(child_args, |(app_str, cmdline_str): (String, String)| {
        use winapi::um::{
            handleapi::CloseHandle,
            processthreadsapi::{
                CreateProcessW, GetExitCodeProcess, PROCESS_INFORMATION, ResumeThread, STARTUPINFOW,
            },
            synchapi::WaitForSingleObject,
            winbase::{CREATE_SUSPENDED, INFINITE, WAIT_OBJECT_0},
        };

        let app = OsStr::new(&app_str).encode_wide().chain(Some(0)).collect::<Vec<u16>>();
        let mut cmdline =
            OsStr::new(&cmdline_str).encode_wide().chain(Some(0)).collect::<Vec<u16>>();
        // SAFETY: zeroing STARTUPINFOW and PROCESS_INFORMATION is valid for Win32.
        let mut si: STARTUPINFOW = unsafe { std::mem::zeroed() };
        si.cb = std::mem::size_of::<STARTUPINFOW>().try_into().unwrap();
        // SAFETY: zeroing PROCESS_INFORMATION is valid for Win32.
        let mut pi: PROCESS_INFORMATION = unsafe { std::mem::zeroed() };

        // SAFETY: all pointers are valid NUL-terminated UTF-16 strings or writable structs.
        let ok = unsafe {
            CreateProcessW(
                app.as_ptr(),
                cmdline.as_mut_ptr(),
                null_mut(),
                null_mut(),
                0,
                CREATE_SUSPENDED,
                null_mut(),
                null_mut(),
                &raw mut si,
                &raw mut pi,
            )
        };
        assert_ne!(ok, 0, "CreateProcessW failed: {}", std::io::Error::last_os_error());

        // SAFETY: `pi.hProcess` and `pi.hThread` are valid handles from `CreateProcessW`.
        unsafe {
            // Previous suspend count must be 1: the detour must not resume a
            // child when the caller passed `CREATE_SUSPENDED`.
            assert_eq!(ResumeThread(pi.hThread), 1, "expected child to remain suspended");
            assert_eq!(WaitForSingleObject(pi.hProcess, INFINITE), WAIT_OBJECT_0);
            let mut exit_code = u32::MAX;
            assert_ne!(GetExitCodeProcess(pi.hProcess, &raw mut exit_code), 0);
            assert_eq!(exit_code, 0);
            CloseHandle(pi.hProcess);
            CloseHandle(pi.hThread);
        }
    })
    .await?;

    assert_contains(&accesses, &target_file, PathAccess::Read);

    Ok(())
}

#[test(tokio::test)]
async fn create_process_w_suspended_32bit_child_stays_suspended_and_reports_loss()
-> anyhow::Result<()> {
    let cmd32 = syswow64_cmd_exe();
    assert!(cmd32.is_file(), "expected 32-bit cmd.exe at {}", cmd32.display());
    let cmd32_str = cmd32.to_str().unwrap().to_owned();

    let cmd = test_utils::command_for_fn!(cmd32_str, |cmd32_str: String| {
        use winapi::um::{
            handleapi::CloseHandle,
            processthreadsapi::{
                CreateProcessW, GetExitCodeProcess, PROCESS_INFORMATION, ResumeThread, STARTUPINFOW,
            },
            synchapi::WaitForSingleObject,
            winbase::{CREATE_SUSPENDED, INFINITE, WAIT_OBJECT_0},
        };

        let app = OsStr::new(&cmd32_str).encode_wide().chain(Some(0)).collect::<Vec<u16>>();
        let mut cmdline =
            OsStr::new("cmd.exe /c exit 0").encode_wide().chain(Some(0)).collect::<Vec<u16>>();
        // SAFETY: zeroing STARTUPINFOW and PROCESS_INFORMATION is valid for Win32.
        let mut si: STARTUPINFOW = unsafe { std::mem::zeroed() };
        si.cb = std::mem::size_of::<STARTUPINFOW>().try_into().unwrap();
        // SAFETY: zeroing PROCESS_INFORMATION is valid for Win32.
        let mut pi: PROCESS_INFORMATION = unsafe { std::mem::zeroed() };

        // SAFETY: all pointers are valid NUL-terminated UTF-16 strings or writable structs.
        let ok = unsafe {
            CreateProcessW(
                app.as_ptr(),
                cmdline.as_mut_ptr(),
                null_mut(),
                null_mut(),
                0,
                CREATE_SUSPENDED,
                null_mut(),
                null_mut(),
                &raw mut si,
                &raw mut pi,
            )
        };
        assert_ne!(ok, 0, "CreateProcessW failed: {}", std::io::Error::last_os_error());

        // SAFETY: `pi.hProcess` and `pi.hThread` are valid handles from `CreateProcessW`.
        unsafe {
            // Previous suspend count must be 1: the cross-architecture fallback
            // must also preserve the caller's `CREATE_SUSPENDED` flag.
            assert_eq!(ResumeThread(pi.hThread), 1, "expected 32-bit child to remain suspended");
            assert_eq!(WaitForSingleObject(pi.hProcess, INFINITE), WAIT_OBJECT_0);
            let mut exit_code = u32::MAX;
            assert_ne!(GetExitCodeProcess(pi.hProcess, &raw mut exit_code), 0);
            assert_eq!(exit_code, 0);
            CloseHandle(pi.hProcess);
            CloseHandle(pi.hThread);
        }
    });

    let Err(fspy::TrackingIncomplete::UnsupportedProcessArchitecture { program, machine }) =
        test_utils::run_tracked(fspy::Command::from(cmd)).await?
    else {
        panic!("expected UnsupportedProcessArchitecture tracking loss");
    };
    assert_eq!(machine, 0x014c);
    let program = program.expect("expected 32-bit child executable path");
    assert_is_syswow64_cmd(&program);

    Ok(())
}

/// Arbitrary Code Guard forbids a process to generate code, which installing
/// hooks takes. The program must run on untracked, and the run must say so.
#[test(tokio::test)]
async fn process_that_forbids_dynamic_code_reports_loss() -> anyhow::Result<()> {
    let system_root = std::env::var("SystemRoot")?;
    let cmd_exe = std::path::PathBuf::from(system_root).join("System32").join("cmd.exe");

    let cmd =
        test_utils::command_for_fn!(cmd_exe.to_str().unwrap().to_owned(), |cmd_exe: String| {
            use winapi::um::{
                handleapi::CloseHandle,
                processthreadsapi::{
                    DeleteProcThreadAttributeList, GetExitCodeProcess,
                    InitializeProcThreadAttributeList, UpdateProcThreadAttribute,
                },
                synchapi::WaitForSingleObject,
                winbase::{EXTENDED_STARTUPINFO_PRESENT, INFINITE, STARTUPINFOEXW, WAIT_OBJECT_0},
            };

            // From `WinBase.h`; winapi doesn't define them.
            const PROC_THREAD_ATTRIBUTE_MITIGATION_POLICY: usize = 0x0002_0007;
            const PROCESS_CREATION_MITIGATION_POLICY_PROHIBIT_DYNAMIC_CODE_ALWAYS_ON: u64 = 1 << 36;

            let app = OsStr::new(&cmd_exe).encode_wide().chain(Some(0)).collect::<Vec<u16>>();
            let mut cmdline =
                OsStr::new("cmd.exe /c exit 7").encode_wide().chain(Some(0)).collect::<Vec<u16>>();
            let mut policy = PROCESS_CREATION_MITIGATION_POLICY_PROHIBIT_DYNAMIC_CODE_ALWAYS_ON;
            let mut attributes_size = 0;
            // SAFETY: a null list asks for the size a list of one attribute takes.
            unsafe {
                InitializeProcThreadAttributeList(null_mut(), 1, 0, &raw mut attributes_size)
            };
            let mut attributes = vec![0_u64; attributes_size.div_ceil(size_of::<u64>())];
            // SAFETY: zeroing STARTUPINFOEXW is valid for Win32.
            let mut si: STARTUPINFOEXW = unsafe { std::mem::zeroed() };
            si.StartupInfo.cb = size_of::<STARTUPINFOEXW>().try_into().unwrap();
            si.lpAttributeList = attributes.as_mut_ptr().cast();
            // SAFETY: zeroing PROCESS_INFORMATION is valid for Win32.
            let mut pi: PROCESS_INFORMATION = unsafe { std::mem::zeroed() };

            // SAFETY: the list has the size asked for, and it and the policy
            // outlive the call that creates the process. The strings are
            // NUL-terminated, and the handles valid once the process exists.
            unsafe {
                assert_ne!(
                    InitializeProcThreadAttributeList(
                        si.lpAttributeList,
                        1,
                        0,
                        &raw mut attributes_size
                    ),
                    0
                );
                assert_ne!(
                    UpdateProcThreadAttribute(
                        si.lpAttributeList,
                        0,
                        PROC_THREAD_ATTRIBUTE_MITIGATION_POLICY,
                        (&raw mut policy).cast(),
                        size_of_val(&policy),
                        null_mut(),
                        null_mut(),
                    ),
                    0
                );
                let ok = CreateProcessW(
                    app.as_ptr(),
                    cmdline.as_mut_ptr(),
                    null_mut(),
                    null_mut(),
                    0,
                    EXTENDED_STARTUPINFO_PRESENT,
                    null_mut(),
                    null_mut(),
                    &raw mut si.StartupInfo,
                    &raw mut pi,
                );
                assert_ne!(ok, 0, "CreateProcessW failed: {}", std::io::Error::last_os_error());
                DeleteProcThreadAttributeList(si.lpAttributeList);

                assert_eq!(WaitForSingleObject(pi.hProcess, INFINITE), WAIT_OBJECT_0);
                let mut exit_code = u32::MAX;
                assert_ne!(GetExitCodeProcess(pi.hProcess, &raw mut exit_code), 0);
                assert_eq!(exit_code, 7);
                CloseHandle(pi.hProcess);
                CloseHandle(pi.hThread);
            }
        });

    let Err(fspy::TrackingIncomplete::HookInstallFailed { program, .. }) =
        test_utils::run_tracked(fspy::Command::from(cmd)).await?
    else {
        panic!("expected HookInstallFailed tracking loss");
    };
    let program = program.expect("expected the executable path");
    assert!(program.ends_with(r"System32\cmd.exe"), "{}", program.display());

    Ok(())
}
