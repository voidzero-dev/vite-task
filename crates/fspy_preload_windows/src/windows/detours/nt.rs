use alloc::{boxed::Box, vec::Vec};
use core::{
    alloc::Allocator,
    mem::{offset_of, size_of, size_of_val},
};

use fspy_os::{
    BorrowedHandle, Error,
    fs::{
        CreationDisposition, FileAccess, FileOptions, FileShare, create_file, get_change_time,
        get_final_path_name_in,
    },
    pooled_bump,
};
use fspy_protocol::access::{AccessMode, IpcStr, Path, PathAccess};
use ntapi::{
    ntioapi::{
        FILE_CREATE, FILE_DIRECTORY_FILE, FILE_INFORMATION_CLASS, FILE_OPEN_IF,
        FILE_RENAME_INFORMATION, FileLinkInformation, FileLinkInformationEx, FileRenameInformation,
        FileRenameInformationEx, NtQueryDirectoryFile, NtQueryFullAttributesFile,
        NtQueryInformationByName, PFILE_BASIC_INFORMATION, PFILE_NETWORK_OPEN_INFORMATION,
        PIO_APC_ROUTINE, PIO_STATUS_BLOCK,
    },
    ntpsapi::{
        NtCreateUserProcess, PPS_ATTRIBUTE_LIST, PPS_CREATE_INFO, PS_ATTRIBUTE,
        PS_ATTRIBUTE_IMAGE_NAME, PS_ATTRIBUTE_LIST,
    },
};
use winapi::{
    shared::{
        minwindef::HFILE,
        ntdef::{
            BOOLEAN, HANDLE, NTSTATUS, OBJECT_ATTRIBUTES, PHANDLE, PLARGE_INTEGER,
            POBJECT_ATTRIBUTES, PUNICODE_STRING, PVOID, ULONG, UNICODE_STRING,
        },
    },
    um::winnt::{ACCESS_MASK, GENERIC_READ},
};
use windows_sys::Win32::System::Ioctl::{FSCTL_SET_REPARSE_POINT, FSCTL_SET_REPARSE_POINT_EX};

use crate::windows::{
    client::global_client,
    convert::{ToAbsolutePath, ToAccessMode},
    detour::{Detour, DetourAny},
    verbatim::to_verbatim_in,
};

// CreateProcess ultimately asks NtCreateUserProcess to open the executable image. Some Windows
// versions perform that open entirely inside the syscall, so it never reaches the NtCreateFile and
// query functions hooked below. PS_ATTRIBUTE_IMAGE_NAME is the kernel-facing path that identifies
// the image to open; RTL_USER_PROCESS_PARAMETERS.ImagePathName is only metadata for the child PEB
// and can intentionally name a different file.
//
// Record the image before forwarding the syscall, matching the attempted-access semantics of the
// other NT hooks in this module. This is important for missing executables: the failed lookup is
// still an input access even though NtCreateUserProcess returns an error.
static DETOUR_NT_CREATE_USER_PROCESS: Detour<
    unsafe extern "system" fn(
        process_handle: PHANDLE,
        thread_handle: PHANDLE,
        process_desired_access: ACCESS_MASK,
        thread_desired_access: ACCESS_MASK,
        process_object_attributes: POBJECT_ATTRIBUTES,
        thread_object_attributes: POBJECT_ATTRIBUTES,
        process_flags: ULONG,
        thread_flags: ULONG,
        process_parameters: PVOID,
        create_info: PPS_CREATE_INFO,
        attribute_list: PPS_ATTRIBUTE_LIST,
    ) -> NTSTATUS,
> =
    // SAFETY: initializing Detour with the real NtCreateUserProcess function pointer
    unsafe {
        Detour::new(c"NtCreateUserProcess", NtCreateUserProcess, {
            unsafe extern "system" fn new_fn(
                process_handle: PHANDLE,
                thread_handle: PHANDLE,
                process_desired_access: ACCESS_MASK,
                thread_desired_access: ACCESS_MASK,
                process_object_attributes: POBJECT_ATTRIBUTES,
                thread_object_attributes: POBJECT_ATTRIBUTES,
                process_flags: ULONG,
                thread_flags: ULONG,
                process_parameters: PVOID,
                create_info: PPS_CREATE_INFO,
                attribute_list: PPS_ATTRIBUTE_LIST,
            ) -> NTSTATUS {
                // SAFETY: observing caller memory without changing the forwarded arguments
                unsafe { handle_process_image(attribute_list) };

                // SAFETY: calling the original NtCreateUserProcess with all original arguments
                unsafe {
                    (DETOUR_NT_CREATE_USER_PROCESS.real())(
                        process_handle,
                        thread_handle,
                        process_desired_access,
                        thread_desired_access,
                        process_object_attributes,
                        thread_object_attributes,
                        process_flags,
                        thread_flags,
                        process_parameters,
                        create_info,
                        attribute_list,
                    )
                }
            }
            new_fn
        })
    };

unsafe fn handle_process_image(attribute_list: PPS_ATTRIBUTE_LIST) {
    // SAFETY: NtCreateUserProcess requires its attribute list to remain valid for this call.
    if let Some(image_path) = unsafe { read_process_image_attribute(attribute_list) } {
        #[expect(clippy::disallowed_methods, reason = "the interception's one bump")]
        let bump = pooled_bump();
        let mut verbatim_buf = Vec::new_in(&bump);
        let path = to_verbatim_in(image_path, &mut verbatim_buf)
            .and_then(|image_path| IpcStr::from_wide_in(image_path, &bump))
            .expect("cannot allocate the tracked image path");
        // SAFETY: accessing the global client which was initialized during DLL_PROCESS_ATTACH
        unsafe { global_client() }.send(PathAccess::Read(Path::from_ipc_str(&path)));
    }
}

/// Find the kernel-facing executable name in an `NtCreateUserProcess` attribute list.
///
/// `PS_ATTRIBUTE_LIST` is a variable-length structure: `TotalLength` covers a fixed-size header
/// followed by contiguous `PS_ATTRIBUTE` entries. Its Rust definition contains one placeholder
/// element, so the actual entry count must be derived from `TotalLength`, not from the array type.
///
/// The returned slice borrows the caller's `PS_ATTRIBUTE_IMAGE_NAME` buffer and is valid only while
/// the intercepted `NtCreateUserProcess` call is active.
///
/// # Safety
///
/// `attribute_list` and the image-name buffer it references must remain valid for the duration of
/// the intercepted call, as required by `NtCreateUserProcess`.
unsafe fn read_process_image_attribute<'a>(
    attribute_list: PPS_ATTRIBUTE_LIST,
) -> Option<&'a [u16]> {
    // SAFETY: NtCreateUserProcess keeps a supplied attribute list valid for this call; a null
    // optional pointer is parsed as None.
    let attribute_list = unsafe { attribute_list.as_ref()? };

    // Attributes is a trailing array. Subtract its byte offset to remove the header; the native API
    // contract guarantees that the remaining bytes contain complete PS_ATTRIBUTE entries.
    let attributes_offset = offset_of!(PS_ATTRIBUTE_LIST, Attributes);
    let attribute_count =
        (attribute_list.TotalLength - attributes_offset) / size_of::<PS_ATTRIBUTE>();

    // The Rust field exposes the first placeholder entry as a reference; TotalLength describes how
    // many contiguous entries follow it in the actual variable-length allocation.
    let first_attribute = attribute_list.Attributes.first()?;
    // SAFETY: TotalLength covers a contiguous variable-length tail starting at first_attribute.
    let attributes: &[PS_ATTRIBUTE] = unsafe {
        core::slice::from_raw_parts(core::ptr::from_ref(first_attribute), attribute_count)
    };
    for attribute in attributes {
        if attribute.Attribute != PS_ATTRIBUTE_IMAGE_NAME {
            continue;
        }

        // Unlike a UNICODE_STRING, PS_ATTRIBUTE_IMAGE_NAME stores the path buffer directly in
        // ValuePtr and stores its byte length in Size. It is the image path consumed by the kernel,
        // so do not fall back to the separately spoofable process-parameter path.
        // SAFETY: PS_ATTRIBUTE_IMAGE_NAME stores a valid UTF-16 pointer in ValuePtr for this call;
        // a null pointer is parsed as None.
        let image_path = unsafe { attribute.u.ValuePtr.cast::<u16>().as_ref()? };
        // SAFETY: the attribute contract guarantees a valid UTF-16 buffer of Size bytes for this
        // call. Size is the counted string length, so no NUL-terminator parsing is needed.
        return Some(unsafe {
            core::slice::from_raw_parts(
                core::ptr::from_ref(image_path),
                attribute.Size / size_of::<u16>(),
            )
        });
    }

    None
}

// An open that may create a directory, from `CreateDirectoryW` (`FILE_CREATE`)
// or a caller making it if it's missing (`FILE_OPEN_IF`), is recorded as a
// mkdir, like `mkdir` on Unix, rather than as the read its
// `FILE_LIST_DIRECTORY` access maps to. Listing the directory is recorded by
// `NtQueryDirectoryFile`.
static DETOUR_NT_CREATE_FILE: Detour<
    unsafe extern "system" fn(
        file_handle: PHANDLE,
        desired_access: ACCESS_MASK,
        object_attributes: POBJECT_ATTRIBUTES,
        io_status_block: PIO_STATUS_BLOCK,
        allocation_size: PLARGE_INTEGER,
        file_attributes: ULONG,
        share_access: ULONG,
        create_disposition: ULONG,
        create_options: ULONG,
        ea_buffer: PVOID,
        ea_length: ULONG,
    ) -> HFILE,
> =
    // SAFETY: initializing Detour with the real NtCreateFile function pointer and our replacement
    unsafe {
        Detour::new(c"NtCreateFile", ntapi::ntioapi::NtCreateFile, {
            unsafe extern "system" fn new_nt_create_file(
                file_handle: PHANDLE,
                desired_access: ACCESS_MASK,
                object_attributes: POBJECT_ATTRIBUTES,
                io_status_block: PIO_STATUS_BLOCK,
                allocation_size: PLARGE_INTEGER,
                file_attributes: ULONG,
                share_access: ULONG,
                create_disposition: ULONG,
                create_options: ULONG,
                ea_buffer: PVOID,
                ea_length: ULONG,
            ) -> HFILE {
                if create_options & FILE_DIRECTORY_FILE != 0
                    && matches!(create_disposition, FILE_CREATE | FILE_OPEN_IF)
                {
                    // SAFETY: intercepting directory creation to record it before forwarding to real function
                    unsafe { handle_open(AccessMode::Mkdir, object_attributes) };
                } else {
                    // SAFETY: intercepting file open to record access before forwarding to real function
                    unsafe { handle_open(desired_access, object_attributes) };
                }

                // SAFETY: calling the original NtCreateFile with all original arguments
                unsafe {
                    (DETOUR_NT_CREATE_FILE.real())(
                        file_handle,
                        desired_access,
                        object_attributes,
                        io_status_block,
                        allocation_size,
                        file_attributes,
                        share_access,
                        create_disposition,
                        create_options,
                        ea_buffer,
                        ea_length,
                    )
                }
            }
            new_nt_create_file
        })
    };

// Rename and hard link destinations. `MoveFileExW`, `CreateHardLinkW` and
// `SetFileInformationByHandle` with `FileRenameInfo(Ex)` all end here. The
// destination is recorded before the call, so a failed call is recorded too:
// as a move for a rename, which may move a whole folder, and as a write for a
// hard link, always to a file.
static DETOUR_NT_SET_INFORMATION_FILE: Detour<
    unsafe extern "system" fn(
        file_handle: HANDLE,
        io_status_block: PIO_STATUS_BLOCK,
        file_information: PVOID,
        length: ULONG,
        file_information_class: FILE_INFORMATION_CLASS,
    ) -> NTSTATUS,
> =
    // SAFETY: initializing Detour with the real NtSetInformationFile function pointer
    unsafe {
        Detour::new(c"NtSetInformationFile", ntapi::ntioapi::NtSetInformationFile, {
            unsafe extern "system" fn new_fn(
                file_handle: HANDLE,
                io_status_block: PIO_STATUS_BLOCK,
                file_information: PVOID,
                length: ULONG,
                file_information_class: FILE_INFORMATION_CLASS,
            ) -> NTSTATUS {
                let is_rename = [FileRenameInformation, FileRenameInformationEx]
                    .contains(&file_information_class);
                let is_link =
                    [FileLinkInformation, FileLinkInformationEx].contains(&file_information_class);
                if is_rename || is_link {
                    // Dropped before the original call, which may block.
                    #[expect(clippy::disallowed_methods, reason = "the interception's one bump")]
                    let bump = pooled_bump();
                    // SAFETY: the handle and the information buffer are the caller's,
                    // and the buffer is valid for `length` bytes during this call
                    unsafe {
                        with_destination(file_handle, file_information, length, &bump, |target| {
                            if is_rename {
                                handle_move(file_handle, target, &bump);
                            } else {
                                handle_open_in(AccessMode::Write, target, &bump);
                            }
                        });
                    };
                }
                // SAFETY: calling the original NtSetInformationFile with all original arguments
                unsafe {
                    (DETOUR_NT_SET_INFORMATION_FILE.real())(
                        file_handle,
                        io_status_block,
                        file_information,
                        length,
                        file_information_class,
                    )
                }
            }
            new_fn
        })
    };

/// Calls `record` with the destination of a rename or hard link, from its
/// `FILE_RENAME_INFORMATION`. `FILE_LINK_INFORMATION` and the `Ex` variants
/// (a `ULONG` of flags in place of the `BOOLEAN`) share its layout. The name
/// is relative to `RootDirectory` when that handle is set. Otherwise Win32
/// callers such as `MoveFileExW` pass a full NT path, and a bare name, with no
/// `\`, renames the file within its own folder, whose path is resolved in
/// `allocator`.
///
/// # Safety
///
/// `file_handle` must be the call's source handle, and `file_information`
/// null or valid for `length` bytes, for the duration of the intercepted call.
unsafe fn with_destination<A: Allocator>(
    file_handle: HANDLE,
    file_information: PVOID,
    length: ULONG,
    allocator: &A,
    record: impl FnOnce(POBJECT_ATTRIBUTES),
) {
    #[expect(clippy::cast_possible_truncation, reason = "the structure is a few dozen bytes")]
    const OBJECT_ATTRIBUTES_LENGTH: ULONG = size_of::<OBJECT_ATTRIBUTES>() as ULONG;

    let name_offset = offset_of!(FILE_RENAME_INFORMATION, FileName);
    let Ok(length) = usize::try_from(length) else {
        return;
    };
    if file_information.is_null() || length < name_offset {
        return;
    }
    let info = file_information.cast::<FILE_RENAME_INFORMATION>();
    // SAFETY: the buffer holds at least the fixed part of the structure
    let (root_directory, name_length) =
        unsafe { ((*info).RootDirectory, usize::try_from((*info).FileNameLength).unwrap_or(0)) };
    let name_length = name_length.min(length - name_offset);
    // SAFETY: `FileName` is the trailing array, and `name_length` bytes of it
    // are within the buffer
    let file_name = unsafe {
        core::slice::from_raw_parts(
            core::ptr::addr_of!((*info).FileName).cast::<u16>(),
            name_length / size_of::<u16>(),
        )
    };
    // A bare name is a sibling of the source: resolve it against the source's
    // folder, from the handle's path.
    let mut sibling = Vec::new_in(allocator);
    let file_name = if root_directory.is_null()
        && !file_name.is_empty()
        && !file_name.contains(&u16::from(b'\\'))
    {
        // SAFETY: the source handle stays open for the duration of the call.
        let borrowed_file = unsafe { BorrowedHandle::borrow_raw(file_handle.cast()) };
        let Ok(source) = get_final_path_name_in(borrowed_file, allocator) else {
            return;
        };
        let source_units = source.as_units();
        let Some(folder_end) = source_units.iter().rposition(|c| *c == u16::from(b'\\')) else {
            return;
        };
        let prefix = &source_units[..=folder_end];
        let total_len =
            prefix.len().checked_add(file_name.len()).expect("sibling path length overflow");
        sibling.try_reserve_exact(total_len).expect("failed to allocate sibling path buffer");
        sibling.extend_from_slice(prefix);
        sibling.extend_from_slice(file_name);
        sibling.as_slice()
    } else {
        file_name
    };
    let Ok(name_bytes) = u16::try_from(size_of_val(file_name)) else {
        return;
    };

    let mut object_name = UNICODE_STRING {
        Length: name_bytes,
        MaximumLength: name_bytes,
        Buffer: file_name.as_ptr().cast_mut(),
    };
    let mut object_attributes = OBJECT_ATTRIBUTES {
        Length: OBJECT_ATTRIBUTES_LENGTH,
        RootDirectory: root_directory,
        ObjectName: &raw mut object_name,
        Attributes: 0,
        SecurityDescriptor: core::ptr::null_mut(),
        SecurityQualityOfService: core::ptr::null_mut(),
    };

    record(&raw mut object_attributes);
}

// A reparse point set on a file or folder, which makes it a link, is recorded
// as a write before the call, so a failed call is recorded too, as `symlink`
// is on Unix. `CreateSymbolicLinkW` creates the link with an open that asks
// for `DELETE` and no data access, which isn't recorded (or as a mkdir for a
// folder link), and sets its reparse point here. A junction, as libuv makes
// for Node's `fs.symlink` with `'junction'`, is a folder, recorded as a mkdir,
// with a mount point set here.
static DETOUR_NT_FS_CONTROL_FILE: Detour<
    unsafe extern "system" fn(
        file_handle: HANDLE,
        event: HANDLE,
        apc_routine: PIO_APC_ROUTINE,
        apc_context: PVOID,
        io_status_block: PIO_STATUS_BLOCK,
        fs_control_code: ULONG,
        input_buffer: PVOID,
        input_buffer_length: ULONG,
        output_buffer: PVOID,
        output_buffer_length: ULONG,
    ) -> NTSTATUS,
> =
    // SAFETY: initializing Detour with the real NtFsControlFile function pointer
    unsafe {
        Detour::new(c"NtFsControlFile", ntapi::ntioapi::NtFsControlFile, {
            unsafe extern "system" fn new_fn(
                file_handle: HANDLE,
                event: HANDLE,
                apc_routine: PIO_APC_ROUTINE,
                apc_context: PVOID,
                io_status_block: PIO_STATUS_BLOCK,
                fs_control_code: ULONG,
                input_buffer: PVOID,
                input_buffer_length: ULONG,
                output_buffer: PVOID,
                output_buffer_length: ULONG,
            ) -> NTSTATUS {
                if matches!(fs_control_code, FSCTL_SET_REPARSE_POINT | FSCTL_SET_REPARSE_POINT_EX) {
                    // SAFETY: intercepting reparse point creation to record the file it is set on before forwarding to real function
                    unsafe { handle_open(AccessMode::Write, file_handle) };
                }
                // SAFETY: calling the original NtFsControlFile with all original arguments
                unsafe {
                    (DETOUR_NT_FS_CONTROL_FILE.real())(
                        file_handle,
                        event,
                        apc_routine,
                        apc_context,
                        io_status_block,
                        fs_control_code,
                        input_buffer,
                        input_buffer_length,
                        output_buffer,
                        output_buffer_length,
                    )
                }
            }
            new_fn
        })
    };

static DETOUR_NT_OPEN_FILE: Detour<
    unsafe extern "system" fn(
        file_handle: PHANDLE,
        desired_access: ACCESS_MASK,
        object_attributes: POBJECT_ATTRIBUTES,
        io_status_block: PIO_STATUS_BLOCK,
        share_access: ULONG,
        open_options: ULONG,
    ) -> HFILE,
> =
    // SAFETY: initializing Detour with the real NtOpenFile function pointer and our replacement
    unsafe {
        Detour::new(c"NtOpenFile", ntapi::ntioapi::NtOpenFile, {
            unsafe extern "system" fn new_nt_open_file(
                file_handle: PHANDLE,
                desired_access: ACCESS_MASK,
                object_attributes: POBJECT_ATTRIBUTES,
                io_status_block: PIO_STATUS_BLOCK,
                share_access: ULONG,
                open_options: ULONG,
            ) -> HFILE {
                // SAFETY: intercepting file open to record access before forwarding to real function
                unsafe {
                    handle_open(desired_access, object_attributes);
                }

                // SAFETY: calling the original NtOpenFile with all original arguments
                unsafe {
                    (DETOUR_NT_OPEN_FILE.real())(
                        file_handle,
                        desired_access,
                        object_attributes,
                        io_status_block,
                        share_access,
                        open_options,
                    )
                }
            }
            new_nt_open_file
        })
    };

static DETOUR_NT_QUERY_ATTRIBUTES_FILE: Detour<
    unsafe extern "system" fn(
        object_attributes: POBJECT_ATTRIBUTES,
        file_information: PFILE_BASIC_INFORMATION,
    ) -> HFILE,
> =
    // SAFETY: initializing Detour with the real NtQueryAttributesFile function pointer and our replacement
    unsafe {
        Detour::new(c"NtQueryAttributesFile", ntapi::ntioapi::NtQueryAttributesFile, {
            unsafe extern "system" fn new_nt_query_attrs(
                object_attributes: POBJECT_ATTRIBUTES,
                file_information: PFILE_BASIC_INFORMATION,
            ) -> HFILE {
                // SAFETY: intercepting attribute query to record read access
                unsafe { handle_open(AccessMode::Read, object_attributes) };
                // SAFETY: calling the original NtQueryAttributesFile with all original arguments
                unsafe {
                    (DETOUR_NT_QUERY_ATTRIBUTES_FILE.real())(object_attributes, file_information)
                }
            }
            new_nt_query_attrs
        })
    };

/// Records an access of the file or folder at `path`.
///
/// # Safety
///
/// `path` must be valid for the duration of the intercepted call.
unsafe fn handle_open(access_mode: impl ToAccessMode, path: impl ToAbsolutePath) {
    #[expect(clippy::disallowed_methods, reason = "the interception's one bump")]
    let bump = pooled_bump();
    // SAFETY: the caller passes a valid path
    unsafe { handle_open_in(access_mode, path, &bump) };
}

/// [`handle_open`], with everything it allocates in `allocator`.
///
/// # Safety
///
/// As for [`handle_open`].
unsafe fn handle_open_in<A: Allocator>(
    access_mode: impl ToAccessMode,
    path: impl ToAbsolutePath,
    allocator: &A,
) {
    // SAFETY: converting access mask to AccessMode via FFI-aware trait
    let Some(access_mode) = (unsafe { access_mode.to_access_mode() }) else {
        return;
    };
    // SAFETY: accessing the global client which was initialized during DLL_PROCESS_ATTACH
    let client = unsafe { global_client() };
    // SAFETY: resolving path from Windows object attributes or handle for access tracking
    unsafe {
        path.to_absolute_path(allocator, |path| {
            let Some(path) = path else {
                return Ok(());
            };
            let path = path.as_slice();
            let wildcard_pos = path.iter().rposition(|c| *c == u16::from(b'*'));
            let tracked_path = wildcard_pos.map_or(path, |wildcard_pos| {
                let path_before_wildcard = &path[..wildcard_pos];
                let slash_pos = path_before_wildcard
                    .iter()
                    .rposition(|c| *c == u16::from(b'\\') || *c == u16::from(b'/'))
                    .unwrap_or(0);
                &path[..slash_pos]
            });
            let mut verbatim_buf = Vec::new_in(allocator);
            let tracked_path = to_verbatim_in(tracked_path, &mut verbatim_buf)
                .and_then(|tracked_path| IpcStr::from_wide_in(tracked_path, allocator))
                .map_err(|_| Error::NOMEM)?;
            let tracked_path = Path::from_ipc_str(&tracked_path);
            client.send(if wildcard_pos.is_some() {
                PathAccess::ReadDir { path: tracked_path, changed: None }
            } else {
                access_mode.with_path(tracked_path)
            });
            Ok(())
        })
    }
    .unwrap();
}

/// Records that the entries of the folder open as `folder` are read.
///
/// # Safety
///
/// As for [`handle_open`].
unsafe fn handle_read_dir(folder: HANDLE) {
    #[expect(clippy::disallowed_methods, reason = "the interception's one bump")]
    let bump = pooled_bump();
    // SAFETY: the caller passes the call's folder handle
    let handle = unsafe { BorrowedHandle::borrow_raw(folder.cast()) };
    let changed = folder_change_time(handle, &bump).ok();
    // SAFETY: as above
    unsafe { handle_open_in(AccessMode::ReadDir { changed }, folder, &bump) };
}

/// When the open `folder` last changed.
fn folder_change_time<A: Allocator>(
    folder: BorrowedHandle<'_>,
    allocator: &A,
) -> fspy_os::Result<i64> {
    // `FindFirstFile`, and with it Rust's `read_dir`, opens the folder without
    // the right to read its attributes, so that takes another handle.
    get_change_time(folder).or_else(|_| {
        let path = get_final_path_name_in(folder, allocator)?;
        let folder = create_file(
            path.as_c_str(),
            FileAccess::READ_ATTRIBUTES,
            FileShare::all(),
            None,
            CreationDisposition::OpenExisting,
            FileOptions::BACKUP_SEMANTICS,
            None,
        )?;
        get_change_time(folder.as_handle())
    })
}

/// Records a move of the file or folder open as `source`. A target that can't
/// be resolved is not recorded. A source that can't be is recorded as empty, so
/// the target still is. Both paths are allocated in `allocator`.
///
/// # Safety
///
/// `source` must be the call's source handle, and `target` valid object
/// attributes, for the duration of the intercepted call.
unsafe fn handle_move<A: Allocator>(source: HANDLE, target: POBJECT_ATTRIBUTES, allocator: &A) {
    // SAFETY: the caller passes valid object attributes
    let Some(target) = (unsafe { tracked_path_in(target, allocator) }) else {
        return;
    };
    // SAFETY: the caller passes the call's source handle
    let source = unsafe { tracked_path_in(source, allocator) }.unwrap_or_else(|| {
        IpcStr::from_wide_in(&[], allocator).expect("an empty string needs no allocation")
    });
    // SAFETY: accessing the global client which was initialized during DLL_PROCESS_ATTACH
    unsafe { global_client() }.send(PathAccess::Move {
        source: Path::from_ipc_str(&source),
        target: Path::from_ipc_str(&target),
    });
}

/// The path to record for `path`, in `allocator`, or `None` if it can't be
/// resolved.
///
/// # Safety
///
/// `path` must be valid for the duration of the intercepted call.
unsafe fn tracked_path_in<A: Allocator>(
    path: impl ToAbsolutePath,
    allocator: &A,
) -> Option<Box<IpcStr, &A>> {
    // SAFETY: the caller passes a valid path
    unsafe {
        path.to_absolute_path(allocator, |path| {
            let Some(path) = path else {
                return Ok(None);
            };
            let mut verbatim_buf = Vec::new_in(allocator);
            to_verbatim_in(path.as_slice(), &mut verbatim_buf)
                .and_then(|path| IpcStr::from_wide_in(path, allocator))
                .map(Some)
                .map_err(|_| Error::NOMEM)
        })
    }
    .unwrap()
}

static DETOUR_NT_FULL_QUERY_ATTRIBUTES_FILE: Detour<
    unsafe extern "system" fn(
        object_attributes: POBJECT_ATTRIBUTES,
        file_information: PFILE_NETWORK_OPEN_INFORMATION,
    ) -> HFILE,
> =
    // SAFETY: initializing Detour with the real NtQueryFullAttributesFile function pointer
    unsafe {
        Detour::new(c"NtQueryFullAttributesFile", NtQueryFullAttributesFile, {
            unsafe extern "system" fn new_fn(
                object_attributes: POBJECT_ATTRIBUTES,
                file_information: PFILE_NETWORK_OPEN_INFORMATION,
            ) -> HFILE {
                // SAFETY: intercepting attribute query to record read access
                unsafe { handle_open(GENERIC_READ, object_attributes) };
                // SAFETY: calling the original NtQueryFullAttributesFile
                unsafe {
                    (DETOUR_NT_FULL_QUERY_ATTRIBUTES_FILE.real())(
                        object_attributes,
                        file_information,
                    )
                }
            }
            new_fn
        })
    };

static DETOUR_NT_OPEN_SYMBOLIC_LINK_OBJECT: Detour<
    unsafe extern "system" fn(
        link_handle: PHANDLE,
        desired_access: ACCESS_MASK,
        object_attributes: POBJECT_ATTRIBUTES,
    ) -> HFILE,
> =
    // SAFETY: initializing Detour with the real NtOpenSymbolicLinkObject function pointer
    unsafe {
        Detour::new(c"NtOpenSymbolicLinkObject", ntapi::ntobapi::NtOpenSymbolicLinkObject, {
            unsafe extern "system" fn new_fn(
                link_handle: PHANDLE,
                desired_access: ACCESS_MASK,
                object_attributes: POBJECT_ATTRIBUTES,
            ) -> HFILE {
                // SAFETY: intercepting symlink open to record access
                unsafe { handle_open(desired_access, object_attributes) };
                // SAFETY: calling the original NtOpenSymbolicLinkObject
                unsafe {
                    (DETOUR_NT_OPEN_SYMBOLIC_LINK_OBJECT.real())(
                        link_handle,
                        desired_access,
                        object_attributes,
                    )
                }
            }
            new_fn
        })
    };

static DETOUR_NT_QUERY_INFORMATION_BY_NAME: Detour<
    unsafe extern "system" fn(
        object_attributes: POBJECT_ATTRIBUTES,
        io_status_block: PIO_STATUS_BLOCK,
        file_information: PVOID,
        length: ULONG,
        file_information_class: FILE_INFORMATION_CLASS,
    ) -> HFILE,
> =
    // SAFETY: initializing Detour with the real NtQueryInformationByName function pointer
    unsafe {
        Detour::new(c"NtQueryInformationByName", NtQueryInformationByName, {
            unsafe extern "system" fn new_fn(
                object_attributes: POBJECT_ATTRIBUTES,
                io_status_block: PIO_STATUS_BLOCK,
                file_information: PVOID,
                length: ULONG,
                file_information_class: FILE_INFORMATION_CLASS,
            ) -> HFILE {
                // SAFETY: intercepting information query to record read access
                unsafe { handle_open(GENERIC_READ, object_attributes) };
                // SAFETY: calling the original NtQueryInformationByName
                unsafe {
                    (DETOUR_NT_QUERY_INFORMATION_BY_NAME.real())(
                        object_attributes,
                        io_status_block,
                        file_information,
                        length,
                        file_information_class,
                    )
                }
            }
            new_fn
        })
    };

static DETOUR_NT_QUERY_DIRECTORY_FILE: Detour<
    unsafe extern "system" fn(
        file_handle: HANDLE,
        event: HANDLE,
        apc_routine: PIO_APC_ROUTINE,
        apc_context: PVOID,
        io_status_block: PIO_STATUS_BLOCK,
        file_information: PVOID,
        length: ULONG,
        file_information_class: FILE_INFORMATION_CLASS,
        return_single_entry: BOOLEAN,
        file_name: PUNICODE_STRING,
        restart_scan: BOOLEAN,
    ) -> NTSTATUS,
> =
    // SAFETY: initializing Detour with the real NtQueryDirectoryFile function pointer
    unsafe {
        Detour::new(c"NtQueryDirectoryFile", NtQueryDirectoryFile, {
            unsafe extern "system" fn new_fn(
                file_handle: HANDLE,
                event: HANDLE,
                apc_routine: PIO_APC_ROUTINE,
                apc_context: PVOID,
                io_status_block: PIO_STATUS_BLOCK,
                file_information: PVOID,
                length: ULONG,
                file_information_class: FILE_INFORMATION_CLASS,
                return_single_entry: BOOLEAN,
                file_name: PUNICODE_STRING,
                restart_scan: BOOLEAN,
            ) -> NTSTATUS {
                // SAFETY: intercepting directory query to record directory read access
                unsafe { handle_read_dir(file_handle) };
                // SAFETY: calling the original NtQueryDirectoryFile
                unsafe {
                    (DETOUR_NT_QUERY_DIRECTORY_FILE.real())(
                        file_handle,
                        event,
                        apc_routine,
                        apc_context,
                        io_status_block,
                        file_information,
                        length,
                        file_information_class,
                        return_single_entry,
                        file_name,
                        restart_scan,
                    )
                }
            }
            new_fn
        })
    };

// NtQueryDirectoryFileEx is not in ntapi crate, so we define it here.
// https://learn.microsoft.com/en-us/windows-hardware/drivers/ddi/ntifs/nf-ntifs-ntquerydirectoryfileex
type NtQueryDirectoryFileExFn = unsafe extern "system" fn(
    file_handle: HANDLE,
    event: HANDLE,
    apc_routine: PIO_APC_ROUTINE,
    apc_context: PVOID,
    io_status_block: PIO_STATUS_BLOCK,
    file_information: PVOID,
    length: ULONG,
    file_information_class: FILE_INFORMATION_CLASS,
    query_flags: ULONG,
    file_name: PUNICODE_STRING,
) -> NTSTATUS;

static DETOUR_NT_QUERY_DIRECTORY_FILE_EX: Detour<NtQueryDirectoryFileExFn> =
    // SAFETY: initializing dynamic Detour for NtQueryDirectoryFileEx (resolved at attach time)
    unsafe {
        Detour::dynamic(c"NtQueryDirectoryFileEx", {
            unsafe extern "system" fn new_fn(
                file_handle: HANDLE,
                event: HANDLE,
                apc_routine: PIO_APC_ROUTINE,
                apc_context: PVOID,
                io_status_block: PIO_STATUS_BLOCK,
                file_information: PVOID,
                length: ULONG,
                file_information_class: FILE_INFORMATION_CLASS,
                query_flags: ULONG,
                file_name: PUNICODE_STRING,
            ) -> NTSTATUS {
                // SAFETY: intercepting directory query to record directory read access
                unsafe { handle_read_dir(file_handle) };
                // SAFETY: calling the original NtQueryDirectoryFileEx
                unsafe {
                    (DETOUR_NT_QUERY_DIRECTORY_FILE_EX.real())(
                        file_handle,
                        event,
                        apc_routine,
                        apc_context,
                        io_status_block,
                        file_information,
                        length,
                        file_information_class,
                        query_flags,
                        file_name,
                    )
                }
            }
            new_fn
        })
    };

pub const DETOURS: &[DetourAny] = &[
    DETOUR_NT_CREATE_USER_PROCESS.as_any(),
    DETOUR_NT_CREATE_FILE.as_any(),
    DETOUR_NT_OPEN_FILE.as_any(),
    DETOUR_NT_SET_INFORMATION_FILE.as_any(),
    DETOUR_NT_FS_CONTROL_FILE.as_any(),
    DETOUR_NT_QUERY_ATTRIBUTES_FILE.as_any(),
    DETOUR_NT_FULL_QUERY_ATTRIBUTES_FILE.as_any(),
    DETOUR_NT_OPEN_SYMBOLIC_LINK_OBJECT.as_any(),
    DETOUR_NT_QUERY_INFORMATION_BY_NAME.as_any(),
    DETOUR_NT_QUERY_DIRECTORY_FILE.as_any(),
    DETOUR_NT_QUERY_DIRECTORY_FILE_EX.as_any(),
];
