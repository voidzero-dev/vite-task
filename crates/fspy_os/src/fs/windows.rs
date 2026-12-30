use core::{ffi::c_void, mem::MaybeUninit, ptr, slice};

use bitflags::bitflags;
use windows_sys::Win32::{
    Foundation::{
        ERROR_FILENAME_EXCED_RANGE, ERROR_INSUFFICIENT_BUFFER, ERROR_INVALID_DATA, GENERIC_READ,
        GENERIC_WRITE, INVALID_HANDLE_VALUE, S_OK,
    },
    Storage::FileSystem::{
        CREATE_NEW, CreateFileW, DELETE, FILE_ATTRIBUTE_TEMPORARY, FILE_BASIC_INFO,
        FILE_DISPOSITION_FLAG_DELETE, FILE_DISPOSITION_FLAG_IGNORE_READONLY_ATTRIBUTE,
        FILE_DISPOSITION_FLAG_POSIX_SEMANTICS, FILE_DISPOSITION_INFO_EX, FILE_END_OF_FILE_INFO,
        FILE_FLAG_BACKUP_SEMANTICS, FILE_FLAG_OPEN_REPARSE_POINT, FILE_NAME_NORMALIZED,
        FILE_READ_ATTRIBUTES, FILE_SHARE_DELETE, FILE_SHARE_READ, FILE_SHARE_WRITE, FileBasicInfo,
        FileDispositionInfoEx, FileEndOfFileInfo, GetFileInformationByHandleEx, GetFileSizeEx,
        GetFinalPathNameByHandleW, OPEN_EXISTING, SetFileInformationByHandle, TRUNCATE_EXISTING,
    },
    System::{IO::DeviceIoControl, Ioctl::FSCTL_SET_SPARSE},
    UI::Shell::{PATHCCH_ALLOW_LONG_PATHS, PATHCCH_MAX_CCH, PathCchCombineEx},
};

use crate::{
    BorrowedHandle, Error, Fat, OwnedHandle, Result, SecurityAttributes, WideCStr, bool_result,
};

bitflags! {
    /// What the handle from [`create_file`] may be used for.
    #[derive(Clone, Copy, Debug, Eq, PartialEq)]
    pub struct FileAccess: u32 {
        /// Reading (`GENERIC_READ`).
        const GENERIC_READ = GENERIC_READ;
        /// Writing (`GENERIC_WRITE`).
        const GENERIC_WRITE = GENERIC_WRITE;
        /// Deleting the file, as [`set_posix_delete`] does.
        const DELETE = DELETE;
        /// Reading only the attributes and times.
        const READ_ATTRIBUTES = FILE_READ_ATTRIBUTES;
    }

    /// What others may open the file for while the handle from [`create_file`]
    /// is open.
    #[derive(Clone, Copy, Debug, Eq, PartialEq)]
    pub struct FileShare: u32 {
        /// Reading.
        const READ = FILE_SHARE_READ;
        /// Writing.
        const WRITE = FILE_SHARE_WRITE;
        /// Deleting or renaming the file.
        const DELETE = FILE_SHARE_DELETE;
    }

    /// Attributes and options for [`create_file`].
    #[derive(Clone, Copy, Debug, Eq, PartialEq)]
    pub struct FileOptions: u32 {
        /// Keep the contents in memory if possible, and avoid writing them to
        /// disk (`FILE_ATTRIBUTE_TEMPORARY`).
        const TEMPORARY = FILE_ATTRIBUTE_TEMPORARY;
        /// If the path is a reparse point, such as a symbolic link, open it
        /// instead of its target.
        const OPEN_REPARSE_POINT = FILE_FLAG_OPEN_REPARSE_POINT;
        /// Needed to open a folder.
        const BACKUP_SEMANTICS = FILE_FLAG_BACKUP_SEMANTICS;
    }
}

/// What [`create_file`] does if the file exists or doesn't.
// `CREATE_ALWAYS` and `OPEN_ALWAYS` are left out: they only say whether the
// file existed through `GetLastError`, which `create_file` doesn't return.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
#[repr(u32)]
pub enum CreationDisposition {
    /// Create the file, or fail if it exists.
    CreateNew = CREATE_NEW,
    /// Open the file, or fail if it doesn't exist.
    OpenExisting = OPEN_EXISTING,
    /// Open the file and make it empty, or fail if it doesn't exist. This needs
    /// [`FileAccess::GENERIC_WRITE`].
    TruncateExisting = TRUNCATE_EXISTING,
}

/// Opens or creates a file with `CreateFileW`.
///
/// With `None` for `security_attributes`, child processes don't inherit the
/// handle. `template_file` is a file whose attributes a new file gets.
///
/// # Errors
///
/// Returns the error from `CreateFileW`.
#[expect(clippy::needless_pass_by_value, reason = "CStr is a borrowed value type")]
pub fn create_file<R>(
    path: WideCStr<'_, R>,
    access: FileAccess,
    share: FileShare,
    security_attributes: Option<&SecurityAttributes>,
    disposition: CreationDisposition,
    options: FileOptions,
    template_file: Option<BorrowedHandle<'_>>,
) -> Result<OwnedHandle> {
    let security_attributes = security_attributes.map_or(ptr::null(), SecurityAttributes::as_raw);
    let template_file = template_file.map_or(ptr::null_mut(), |file| file.as_raw_handle());

    // SAFETY: `path` and the optional security-attributes pointer remain
    // readable for the call, and the optional template handle remains open.
    // Windows validates the template's object type and all scalar options.
    let handle = unsafe {
        CreateFileW(
            path.as_ptr(),
            access.bits(),
            share.bits(),
            security_attributes,
            disposition as u32,
            options.bits(),
            template_file,
        )
    };
    if handle == INVALID_HANDLE_VALUE {
        Err(crate::Error::last_os_error())
    } else {
        // SAFETY: `CreateFileW` returned a valid, newly owned handle.
        Ok(unsafe { OwnedHandle::from_raw_handle(handle) })
    }
}

/// Returns the size of a file in bytes.
///
/// # Errors
///
/// Returns the error from `GetFileSizeEx`.
pub fn get_file_size(file: BorrowedHandle<'_>) -> Result<i64> {
    let mut size = 0;
    // SAFETY: `file` keeps the opaque handle open and `size` is writable for
    // the call. Windows rejects handles that do not support a size query.
    bool_result(unsafe { GetFileSizeEx(file.as_raw_handle(), &raw mut size) })?;
    Ok(size)
}

/// Returns when the content, the entries or the metadata of a file last changed,
/// in units of 100 nanoseconds since 1601. The handle needs
/// [`FileAccess::READ_ATTRIBUTES`].
///
/// # Errors
///
/// Returns the error from `GetFileInformationByHandleEx`.
pub fn get_change_time(file: BorrowedHandle<'_>) -> Result<i64> {
    const INFO_SIZE: u32 = 40;
    const _: [(); 40] = [(); size_of::<FILE_BASIC_INFO>()];

    let mut info = FILE_BASIC_INFO::default();
    // SAFETY: `file` keeps the handle open, and `info` is the struct that
    // Windows fills for this class.
    bool_result(unsafe {
        GetFileInformationByHandleEx(
            file.as_raw_handle(),
            FileBasicInfo,
            (&raw mut info).cast(),
            INFO_SIZE,
        )
    })?;
    Ok(info.ChangeTime)
}

/// Writes the path of an open file to the start of `buf` and returns it.
///
/// Links in the path are resolved, and it starts with `\\?\`.
///
/// # Errors
///
/// Returns [`Error::INSUFFICIENT_BUFFER`] if the path and its terminating NUL
/// don't fit in `buf`, or another error from `GetFinalPathNameByHandleW`.
pub fn get_final_path_name<'buf>(
    file: BorrowedHandle<'_>,
    buf: &'buf mut [MaybeUninit<u16>],
) -> Result<WideCStr<'buf, Fat>> {
    if buf.is_empty() {
        return Err(Error::INSUFFICIENT_BUFFER);
    }
    let cap_u32 = u32::try_from(buf.len()).unwrap_or(u32::MAX);
    // SAFETY: `file` keeps the opaque handle open for the call and `buf` is
    // writable for at least `cap_u32` UTF-16 code units. Windows validates
    // that `file` is a valid file handle.
    let ret = unsafe {
        GetFinalPathNameByHandleW(
            file.as_raw_handle(),
            buf.as_mut_ptr().cast(),
            cap_u32,
            FILE_NAME_NORMALIZED,
        )
    };
    if ret == 0 {
        return Err(Error::last_os_error());
    }
    // When the buffer is too small, `GetFinalPathNameByHandleW` returns the
    // required length *including* the terminating NUL (`>= cap_u32`). On
    // success, it returns the written length *excluding* the terminating NUL
    // (`< cap_u32`).
    if ret >= cap_u32 {
        return Err(Error::INSUFFICIENT_BUFFER);
    }
    let written = usize::try_from(ret).map_err(|_| Error::INSUFFICIENT_BUFFER)?;
    let len_with_nul =
        written.checked_add(1).filter(|&n| n <= buf.len()).ok_or(Error::INSUFFICIENT_BUFFER)?;
    // SAFETY: `GetFinalPathNameByHandleW` initialized `written` UTF-16 code
    // units followed by a terminating NUL within `buf`.
    let units = unsafe { slice::from_raw_parts(buf.as_ptr().cast::<u16>(), len_with_nul) };
    WideCStr::<Fat>::from_units_with_nul(units)
        .ok_or_else(|| Error::from_raw_os_error(ERROR_INVALID_DATA))
}

/// Joins `more` to the path `base`, writes the result to the start of `buf` and
/// returns it.
///
/// This calls `PathCchCombineEx` with `PATHCCH_ALLOW_LONG_PATHS`, which also
/// resolves `.` and `..`.
///
/// # Errors
///
/// Returns [`Error::INSUFFICIENT_BUFFER`] if the path and its terminating NUL
/// don't fit in `buf`, or another error from `PathCchCombineEx`.
#[expect(clippy::needless_pass_by_value, reason = "CStr is a borrowed value type")]
pub fn combine_paths<'buf, R1, R2>(
    base: WideCStr<'_, R1>,
    more: WideCStr<'_, R2>,
    buf: &'buf mut [MaybeUninit<u16>],
) -> Result<WideCStr<'buf, Fat>> {
    const FACILITY_WIN32_MASK: u32 = 0xFFFF_0000;
    const FACILITY_WIN32_PREFIX: u32 = 0x8007_0000;
    const STRSAFE_E_INSUFFICIENT_BUFFER: u32 = FACILITY_WIN32_PREFIX | ERROR_INSUFFICIENT_BUFFER;
    const HRESULT_FILENAME_EXCED_RANGE: u32 = FACILITY_WIN32_PREFIX | ERROR_FILENAME_EXCED_RANGE;

    if buf.is_empty() {
        return Err(Error::INSUFFICIENT_BUFFER);
    }
    let max_cch = usize::try_from(PATHCCH_MAX_CCH).unwrap_or(32_768);
    let cch = buf.len().min(max_cch);
    // SAFETY: `buf` is writable for `cch` UTF-16 code units, and `base` and
    // `more` are valid NUL-terminated wide strings for the call.
    let hr = unsafe {
        PathCchCombineEx(
            buf.as_mut_ptr().cast(),
            cch,
            base.as_ptr(),
            more.as_ptr(),
            PATHCCH_ALLOW_LONG_PATHS,
        )
    };
    if hr != S_OK {
        let code = hr.cast_unsigned();
        // `PathCchCombineEx` returns `STRSAFE_E_INSUFFICIENT_BUFFER` for short
        // buffers, and `HRESULT_FROM_WIN32(ERROR_FILENAME_EXCED_RANGE)` when
        // the combined path exceeds `MAX_PATH` and does not fit in `cch`.
        if code == STRSAFE_E_INSUFFICIENT_BUFFER
            || (code == HRESULT_FILENAME_EXCED_RANGE && cch < max_cch)
        {
            return Err(Error::INSUFFICIENT_BUFFER);
        }
        let raw = if (code & FACILITY_WIN32_MASK) == FACILITY_WIN32_PREFIX {
            code & 0xFFFF
        } else {
            code
        };
        return Err(Error::from_raw_os_error(raw));
    }

    let raw = buf.as_ptr().cast::<u16>();
    for len in 0..cch {
        // SAFETY: `PathCchCombineEx` returned `S_OK`, so every UTF-16 unit up
        // to and including the terminating NUL within `cch` is initialized.
        if unsafe { raw.add(len).read() } == 0 {
            // SAFETY: all `len + 1` units were initialized and the sole NUL is
            // at index `len`.
            let units = unsafe { slice::from_raw_parts(raw, len + 1) };
            // SAFETY: `units[..len]` has no NUL and `units[len] == 0`.
            return Ok(unsafe { WideCStr::<Fat>::from_units_with_nul_unchecked(units) });
        }
    }
    Err(Error::from_raw_os_error(ERROR_INVALID_DATA))
}

/// Makes a file sparse, so that parts that were never written take no disk space.
///
/// `file` must be open for writing, and not for overlapped I/O.
///
/// # Errors
///
/// Returns the error from `DeviceIoControl` with `FSCTL_SET_SPARSE`. It fails on
/// volumes that don't support sparse files.
pub fn set_sparse(file: BorrowedHandle<'_>) -> Result<()> {
    let mut bytes_returned = 0;
    // SAFETY: `file` keeps the opaque handle open. `FSCTL_SET_SPARSE` accepts
    // null input and output buffers, and `bytes_returned` is writable for the
    // synchronous call (`kernelbase` waits before returning even if an
    // overlapped handle pends, so `bytes_returned` is never written after
    // return). Windows validates that `file` supports this control code.
    bool_result(unsafe {
        DeviceIoControl(
            file.as_raw_handle(),
            FSCTL_SET_SPARSE,
            ptr::null(),
            0,
            ptr::null_mut(),
            0,
            &raw mut bytes_returned,
            ptr::null_mut(),
        )
    })
}

/// Sets the length of a file that is open for writing.
///
/// # Errors
///
/// Returns the error from `SetFileInformationByHandle` with `FileEndOfFileInfo`.
/// It fails if `len` is negative.
pub fn set_end_of_file(file: BorrowedHandle<'_>, len: i64) -> Result<()> {
    const INFO_SIZE: u32 = 8;
    const _: [(); 8] = [(); size_of::<FILE_END_OF_FILE_INFO>()];

    let info = FILE_END_OF_FILE_INFO { EndOfFile: len };
    // SAFETY: `file` keeps the opaque handle open. `info` is initialized and
    // has the type and exact size required by `FileEndOfFileInfo`; Windows
    // validates the handle type and access rights.
    bool_result(unsafe {
        SetFileInformationByHandle(
            file.as_raw_handle(),
            FileEndOfFileInfo,
            (&raw const info).cast::<c_void>(),
            INFO_SIZE,
        )
    })
}

/// Deletes a file when `file` is closed, even if it is read-only.
///
/// The path is gone as soon as `file` is closed. Other handles to the file keep
/// working, as on Unix.
///
/// `file` must have been opened with [`FileAccess::DELETE`]. This needs NTFS and
/// Windows 10 1809 or later.
///
/// # Errors
///
/// Returns the error from `SetFileInformationByHandle` with
/// `FileDispositionInfoEx`.
pub fn set_posix_delete(file: BorrowedHandle<'_>) -> Result<()> {
    const INFO_SIZE: u32 = 4;
    const _: [(); 4] = [(); size_of::<FILE_DISPOSITION_INFO_EX>()];

    let info = FILE_DISPOSITION_INFO_EX {
        Flags: FILE_DISPOSITION_FLAG_DELETE
            | FILE_DISPOSITION_FLAG_POSIX_SEMANTICS
            | FILE_DISPOSITION_FLAG_IGNORE_READONLY_ATTRIBUTE,
    };
    // SAFETY: `file` keeps the opaque handle open. `info` is initialized and
    // has the type and exact size required by `FileDispositionInfoEx`; Windows
    // validates the handle type, access rights, and supported flags.
    bool_result(unsafe {
        SetFileInformationByHandle(
            file.as_raw_handle(),
            FileDispositionInfoEx,
            (&raw const info).cast::<c_void>(),
            INFO_SIZE,
        )
    })
}

#[cfg(test)]
mod tests {
    use std::{
        ffi::OsString,
        fs::File,
        os::windows::{
            ffi::{OsStrExt as _, OsStringExt as _},
            io::AsRawHandle as _,
        },
    };

    use super::*;

    #[test]
    fn queries_final_path_name_into_caller_buffer() {
        let dir = temp_dir::TempDir::new().unwrap();
        let expected = dir.path().canonicalize().unwrap().join("sample.txt");
        let file = File::create(&expected).unwrap();
        // SAFETY: `file` stays open for the duration of this test.
        let handle = unsafe { BorrowedHandle::borrow_raw(file.as_raw_handle()) };

        let mut empty = [];
        assert_eq!(get_final_path_name(handle, &mut empty).err(), Some(Error::INSUFFICIENT_BUFFER));

        let mut tiny = [MaybeUninit::uninit(); 4];
        assert_eq!(get_final_path_name(handle, &mut tiny).err(), Some(Error::INSUFFICIENT_BUFFER));

        let mut buf = vec![MaybeUninit::uninit(); 32_768];
        let actual = get_final_path_name(handle, &mut buf).unwrap();
        assert_eq!(OsString::from_wide(actual.as_units()), expected.as_os_str());
        assert_eq!(actual.as_units_with_nul().last(), Some(&0));
    }

    #[test]
    fn change_time_of_a_folder_shows_a_new_entry() {
        let dir = temp_dir::TempDir::new().unwrap();
        let path: Vec<u16> = dir.path().as_os_str().encode_wide().chain([0]).collect();
        let folder = create_file(
            WideCStr::<Fat>::from_units_with_nul(&path).unwrap(),
            FileAccess::READ_ATTRIBUTES,
            FileShare::all(),
            None,
            CreationDisposition::OpenExisting,
            FileOptions::BACKUP_SEMANTICS,
            None,
        )
        .unwrap();
        let before = get_change_time(folder.as_handle()).unwrap();
        assert_ne!(before, 0);
        assert_eq!(get_change_time(folder.as_handle()), Ok(before));
        // The first files can be made within the same tick of the clock.
        let mut added = 0;
        while get_change_time(folder.as_handle()) == Ok(before) {
            File::create(dir.path().join(added.to_string())).unwrap();
            added += 1;
        }
    }

    #[test]
    fn combines_paths_into_caller_buffer() {
        let base = crate::wide_cstr!(r"C:\foo");
        let more = crate::wide_cstr!(r"bar\baz");

        let mut empty = [];
        assert_eq!(combine_paths(base, more, &mut empty).err(), Some(Error::INSUFFICIENT_BUFFER));

        let mut tiny = [MaybeUninit::uninit(); 4];
        assert_eq!(combine_paths(base, more, &mut tiny).err(), Some(Error::INSUFFICIENT_BUFFER));

        let mut buf = [MaybeUninit::uninit(); 64];
        let combined = combine_paths(base, more, &mut buf).unwrap();
        assert_eq!(OsString::from_wide(combined.as_units()), OsString::from(r"C:\foo\bar\baz"));
    }
}
