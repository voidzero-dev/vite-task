use core::slice;

use fspy_os::Error;
use fspy_protocol::access::AccessMode;
use ntapi::ntioapi::FILE_DIRECTORY_FILE;
use widestring::{U16CStr, U16Str};
use winapi::{
    ctypes::c_long,
    shared::{
        ntdef::{ULONG, UNICODE_STRING},
        winerror::NO_ERROR,
    },
    um::winnt::{
        ACCESS_MASK, DELETE, FILE_APPEND_DATA, FILE_EXECUTE, FILE_LIST_DIRECTORY,
        FILE_READ_ATTRIBUTES, FILE_READ_DATA, FILE_WRITE_DATA, GENERIC_ALL, GENERIC_EXECUTE,
        GENERIC_READ, GENERIC_WRITE, MAXIMUM_ALLOWED,
    },
};

/// Converts the Win32 error code that a Detours function returned.
pub const fn ck_long(val: c_long) -> fspy_os::Result<()> {
    if val.cast_unsigned() == NO_ERROR {
        Ok(())
    } else {
        Err(Error::from_raw_os_error(val.cast_unsigned()))
    }
}

pub unsafe fn get_u16_str(ustring: &UNICODE_STRING) -> &U16Str {
    // https://learn.microsoft.com/en-us/windows/win32/api/subauth/ns-subauth-unicode_string
    // UNICODE_STRING.Length is in bytes
    let u16_count = ustring.Length / 2;
    let chars: &[u16] = if u16_count == 0 {
        // If length is zero, we can't use slice::from_raw_parts as it requires a non-null pointer but
        // Buffer may be null in that case.
        &[]
    } else {
        // SAFETY: UNICODE_STRING.Buffer points to a valid u16 array of Length/2 elements
        unsafe { slice::from_raw_parts(ustring.Buffer, usize::from(u16_count)) }
    };
    U16CStr::from_slice_truncate(chars).map_or_else(|_| chars.into(), U16CStr::as_ustr)
}

/// The access an open asking for `desired_access` is recorded as, or `None`
/// if it isn't recorded. An open asking for `DELETE` and no data access, as
/// deleting a file or folder or renaming it does, doesn't read the path, like
/// `unlink`, `rmdir` and a rename's source, which aren't recorded on Unix.
/// The attribute access such opens add doesn't make them reads, and
/// `FILE_DELETE_ON_CLOSE` requires `DELETE`, so it needs no check of its own.
/// Any other open is a write if it asks to write the data, and a read
/// otherwise, attribute-only opens such as a stat included.
pub const fn access_mask_to_mode(desired_access: ACCESS_MASK) -> Option<AccessMode> {
    const DATA_ACCESS: ACCESS_MASK = FILE_READ_DATA
        | FILE_WRITE_DATA
        | FILE_APPEND_DATA
        | FILE_EXECUTE
        | GENERIC_READ
        | GENERIC_WRITE
        | GENERIC_EXECUTE
        | GENERIC_ALL
        | MAXIMUM_ALLOWED;
    if desired_access & DELETE != 0 && desired_access & DATA_ACCESS == 0 {
        return None;
    }
    let has_write =
        (desired_access & (FILE_WRITE_DATA | FILE_APPEND_DATA | GENERIC_WRITE | GENERIC_ALL)) != 0;
    let has_read = (desired_access & (FILE_READ_DATA | GENERIC_READ | GENERIC_ALL)) != 0;
    Some(if has_write {
        if has_read { AccessMode::ReadWrite } else { AccessMode::Write }
    } else {
        AccessMode::Read
    })
}

/// The access to open a folder with, if an open asks to list one without asking
/// to read its attributes. `FindFirstFile`, and with it Rust's `read_dir`, does.
/// With that right, its handle also tells when the folder last changed. Other
/// opens of folders have it already: `CreateFile` always asks for it.
pub const fn folder_access(
    desired_access: ACCESS_MASK,
    open_options: ULONG,
) -> Option<ACCESS_MASK> {
    /// What these stand for includes `FILE_READ_ATTRIBUTES`.
    const READS_ATTRIBUTES: ACCESS_MASK =
        FILE_READ_ATTRIBUTES | GENERIC_READ | GENERIC_EXECUTE | GENERIC_ALL | MAXIMUM_ALLOWED;

    if open_options & FILE_DIRECTORY_FILE != 0
        && desired_access & FILE_LIST_DIRECTORY != 0
        && desired_access & READS_ATTRIBUTES == 0
    {
        Some(desired_access | FILE_READ_ATTRIBUTES)
    } else {
        None
    }
}

#[cfg(test)]
mod tests {
    #[test]
    fn listed_folder_is_opened_with_its_attributes() {
        use ntapi::ntioapi::{FILE_DIRECTORY_FILE, FILE_SYNCHRONOUS_IO_NONALERT};
        use winapi::um::winnt::{
            FILE_LIST_DIRECTORY, FILE_READ_ATTRIBUTES, FILE_TRAVERSE, GENERIC_READ, SYNCHRONIZE,
        };

        use super::folder_access;

        let options = FILE_DIRECTORY_FILE | FILE_SYNCHRONOUS_IO_NONALERT;
        let list = FILE_LIST_DIRECTORY | SYNCHRONIZE;
        assert_eq!(folder_access(list, options), Some(list | FILE_READ_ATTRIBUTES));
        for (access, options) in [
            // It can read them already.
            (list | FILE_READ_ATTRIBUTES, options),
            (GENERIC_READ, options),
            // It doesn't list the folder, or isn't one.
            (FILE_TRAVERSE | SYNCHRONIZE, options),
            (list, FILE_SYNCHRONOUS_IO_NONALERT),
        ] {
            assert_eq!(folder_access(access, options), None);
        }
    }

    #[test]
    fn generic_all_reads_and_writes() {
        use fspy_protocol::access::AccessMode;
        use winapi::um::winnt::{GENERIC_ALL, SYNCHRONIZE};

        use super::access_mask_to_mode;

        assert_eq!(access_mask_to_mode(GENERIC_ALL), Some(AccessMode::ReadWrite));
        assert_eq!(access_mask_to_mode(GENERIC_ALL | SYNCHRONIZE), Some(AccessMode::ReadWrite));
    }

    #[test]
    fn delete_only_opens_are_not_recorded() {
        use fspy_protocol::access::AccessMode;
        use winapi::um::winnt::{
            DELETE, FILE_READ_ATTRIBUTES, FILE_READ_DATA, FILE_WRITE_ATTRIBUTES, GENERIC_READ,
            GENERIC_WRITE, SYNCHRONIZE,
        };

        use super::access_mask_to_mode;

        // std's `remove_dir_all`, `DeleteFileW`, and libuv's unlink.
        for access in [
            DELETE,
            DELETE | FILE_READ_ATTRIBUTES | SYNCHRONIZE,
            DELETE | FILE_READ_ATTRIBUTES | FILE_WRITE_ATTRIBUTES | SYNCHRONIZE,
        ] {
            assert_eq!(access_mask_to_mode(access), None);
        }
        assert_eq!(access_mask_to_mode(DELETE | FILE_READ_DATA), Some(AccessMode::Read));
        assert_eq!(
            access_mask_to_mode(DELETE | GENERIC_READ | GENERIC_WRITE),
            Some(AccessMode::ReadWrite)
        );
        assert_eq!(access_mask_to_mode(FILE_READ_ATTRIBUTES | SYNCHRONIZE), Some(AccessMode::Read));
    }
}
