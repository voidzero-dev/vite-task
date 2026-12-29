use core::{
    alloc::Allocator,
    ffi::CStr,
    fmt::{self, Write as _},
    mem::MaybeUninit,
    ptr::null_mut,
};

use fspy_os::{BorrowedHandle, Error, Fat, Result, WideCStr, current_process};
use ntapi::{
    ntobapi::NtCreateSymbolicLinkObject,
    ntrtl::{RtlDosPathNameToNtPathName_U_WithStatus, RtlFreeUnicodeString, RtlNtStatusToDosError},
};
use winapi::{
    shared::{
        minwindef::{FALSE, MAX_PATH},
        ntdef::{
            HANDLE, InitializeObjectAttributes, NT_SUCCESS, NTSTATUS, OBJ_CASE_INSENSITIVE,
            OBJECT_ATTRIBUTES, UNICODE_STRING,
        },
        winerror::{ERROR_FILENAME_EXCED_RANGE, ERROR_INVALID_NAME},
    },
    um::{
        handleapi::DuplicateHandle,
        processthreadsapi::GetProcessId,
        winnt::{DUPLICATE_CLOSE_SOURCE, DUPLICATE_SAME_ACCESS},
    },
};

use crate::access::IpcStr;

/// `SYMBOLIC_LINK_ALL_ACCESS`.
const SYMBOLIC_LINK_ALL_ACCESS: u32 = 0x000F_0001;

/// The name that a process imports the preload DLL by.
///
/// Detours adds the name to the process's import table, whose names the loader
/// decodes with the ANSI code page of that process. This can differ from the
/// system's: a program's manifest can set it to UTF-8, as `rustc.exe`'s does. So
/// only an ASCII name means the same in every process, and a process that can't
/// find the DLL doesn't start.
///
/// A path that isn't ASCII gets an ASCII alias: a symbolic link in the object
/// manager, like the one that makes `C:` a name for a volume. It isn't a file.
/// Windows removes it when the last handle to it is closed, and only the process
/// that imports the DLL has one, so it's gone when that process ends.
pub struct DllImportName {
    /// ASCII and NUL-terminated, padded with NULs.
    buf: [u8; MAX_PATH],
}

impl DllImportName {
    /// The name by which `process`, which must still be suspended, can import
    /// the DLL at the absolute path `dll_path`. Call it once per process.
    ///
    /// # Errors
    ///
    /// Returns an error if the path needs an alias and Windows can't create it.
    pub fn new_in<A: Allocator>(
        dll_path: &IpcStr,
        process: BorrowedHandle<'_>,
        allocator: A,
    ) -> Result<Self> {
        let dll_path = dll_path
            .to_os_c_string_in(allocator)
            .ok_or_else(|| Error::from_raw_os_error(ERROR_INVALID_NAME))?;
        if let Some(name) = Self::direct(dll_path.as_units()) {
            return Ok(name);
        }

        // SAFETY: `process` is an open handle.
        let process_id = unsafe { GetProcessId(process.as_raw_handle().cast()) };
        if process_id == 0 {
            return Err(Error::last_os_error());
        }
        // No other process has this ID while the alias exists. `\\.\` is how
        // Win32 paths spell the object manager's folder `\??\`.
        let mut name = AsciiBuf::new();
        write!(name, r"\\.\fspy-{process_id}.dll")
            .map_err(|_| Error::from_raw_os_error(ERROR_FILENAME_EXCED_RANGE))?;
        let mut object_name = name.buf.map(u16::from);
        object_name[1] = u16::from(b'?');
        object_name[2] = u16::from(b'?');
        create_link_owned_by(process, &object_name[..name.len], dll_path.as_c_str())?;
        Ok(Self { buf: name.buf })
    }

    /// The path itself, if it means the same in every code page and is short
    /// enough for programs that don't support long paths.
    fn direct(dll_path: &[u16]) -> Option<Self> {
        let mut buf = [0; MAX_PATH];
        if dll_path.len() >= buf.len() {
            return None;
        }
        for (byte, &unit) in buf.iter_mut().zip(dll_path) {
            *byte = u8::try_from(unit).ok().filter(u8::is_ascii)?;
        }
        Some(Self { buf })
    }

    /// The name to pass to Detours.
    #[must_use]
    pub fn as_c_str(&self) -> &CStr {
        CStr::from_bytes_until_nul(&self.buf).unwrap_or_default()
    }
}

/// Creates a symbolic link in the object manager named `name` to the file at
/// the absolute path `target`, which exists as long as `process` does.
fn create_link_owned_by(
    process: BorrowedHandle<'_>,
    name: &[u16],
    target: WideCStr<'_, Fat>,
) -> Result<()> {
    let mut nt_target = MaybeUninit::<UNICODE_STRING>::uninit();
    // SAFETY: `target` is NUL-terminated and not written to, `nt_target` is
    // writable, and the other outputs are optional.
    nt_result(unsafe {
        RtlDosPathNameToNtPathName_U_WithStatus(
            target.as_ptr().cast_mut(),
            nt_target.as_mut_ptr(),
            null_mut(),
            null_mut(),
        )
    })?;
    // SAFETY: the call succeeded, so it initialized `nt_target`.
    let mut nt_target = unsafe { nt_target.assume_init() };

    let link = create_link(name, &mut nt_target);
    // SAFETY: `RtlDosPathNameToNtPathName_U_WithStatus` allocated the string,
    // and nothing uses it from here.
    unsafe { RtlFreeUnicodeString(&raw mut nt_target) };

    // Moves the only handle into `process`: this one is closed even if the call
    // fails.
    // SAFETY: `link` is an open handle that this function owns, `process` is an
    // open process handle, and the output is optional.
    fspy_os::bool_result(unsafe {
        DuplicateHandle(
            current_process().as_raw_handle().cast(),
            link?,
            process.as_raw_handle().cast(),
            null_mut(),
            0,
            FALSE,
            DUPLICATE_SAME_ACCESS | DUPLICATE_CLOSE_SOURCE,
        )
    })
}

/// Creates the link and returns the only handle to it.
fn create_link(name: &[u16], target: &mut UNICODE_STRING) -> Result<HANDLE> {
    let size = u16::try_from(size_of_val(name))
        .map_err(|_| Error::from_raw_os_error(ERROR_FILENAME_EXCED_RANGE))?;
    let mut name =
        UNICODE_STRING { Length: size, MaximumLength: size, Buffer: name.as_ptr().cast_mut() };
    let mut attributes = MaybeUninit::<OBJECT_ATTRIBUTES>::uninit();
    let mut link = null_mut();
    // SAFETY: `attributes` is writable, and `name` outlives it. The kernel only
    // reads the strings. Without `OBJ_PERMANENT`, the link goes away with its
    // last handle, and without `OBJ_INHERIT`, no other process gets one.
    nt_result(unsafe {
        InitializeObjectAttributes(
            attributes.as_mut_ptr(),
            &raw mut name,
            OBJ_CASE_INSENSITIVE,
            null_mut(),
            null_mut(),
        );
        NtCreateSymbolicLinkObject(
            &raw mut link,
            SYMBOLIC_LINK_ALL_ACCESS,
            attributes.as_mut_ptr(),
            target,
        )
    })?;
    Ok(link)
}

fn nt_result(status: NTSTATUS) -> Result<()> {
    if NT_SUCCESS(status) {
        return Ok(());
    }
    // SAFETY: `RtlNtStatusToDosError` accepts any status.
    Err(Error::from_raw_os_error(unsafe { RtlNtStatusToDosError(status) }))
}

/// Formats ASCII text without allocating, and keeps a NUL after it.
struct AsciiBuf {
    buf: [u8; MAX_PATH],
    len: usize,
}

impl AsciiBuf {
    const fn new() -> Self {
        Self { buf: [0; MAX_PATH], len: 0 }
    }
}

impl fmt::Write for AsciiBuf {
    fn write_str(&mut self, str: &str) -> fmt::Result {
        let end = self.len + str.len();
        if end >= self.buf.len() || !str.is_ascii() {
            return Err(fmt::Error);
        }
        self.buf[self.len..end].copy_from_slice(str.as_bytes());
        self.len = end;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use std::{
        alloc::Global,
        ffi::OsStr,
        fs, io,
        os::windows::{io::AsRawHandle as _, process::CommandExt as _},
        process::{Child, Command},
    };

    use winapi::{shared::winerror::ERROR_ALREADY_EXISTS, um::winbase::CREATE_SUSPENDED};

    use super::*;

    struct Suspended(Child);

    impl Suspended {
        fn new() -> Self {
            Self(Command::new("cmd.exe").creation_flags(CREATE_SUSPENDED).spawn().unwrap())
        }

        fn name_of(&self, dll_path: &OsStr) -> Result<String> {
            // SAFETY: the child's handle stays open as long as `self`.
            let process = unsafe { BorrowedHandle::borrow_raw(self.0.as_raw_handle()) };
            DllImportName::new_in(&Box::<IpcStr>::from(dll_path), process, Global)
                .map(|name| name.as_c_str().to_str().unwrap().to_owned())
        }
    }

    impl Drop for Suspended {
        fn drop(&mut self) {
            let _ = self.0.kill();
            let _ = self.0.wait();
        }
    }

    #[test]
    fn short_ascii_path_is_used_directly() {
        let child = Suspended::new();
        let longest = format!(r"C:\{}", "a".repeat(MAX_PATH - 4));
        assert_eq!(child.name_of(longest.as_ref()).unwrap(), longest);
    }

    #[test]
    fn other_paths_get_an_alias_that_lives_as_long_as_the_process() {
        let temp = tempfile::tempdir().unwrap();
        let long = ["d".repeat(150), "e".repeat(150)].join(r"\");
        for dir in ["Jos\u{e9}", "\u{9879}\u{76ee}", &long] {
            let dir = temp.path().join(dir);
            fs::create_dir_all(&dir).unwrap();
            let path = dir.join("a.dll");
            fs::write(&path, dir.as_os_str().as_encoded_bytes()).unwrap();

            let child = Suspended::new();
            let name = child.name_of(path.as_os_str()).unwrap();
            assert_eq!(name, format!(r"\\.\fspy-{}.dll", child.0.id()));
            assert_eq!(fs::read(&name).unwrap(), dir.as_os_str().as_encoded_bytes());

            // The name is taken now.
            let error = child.name_of(path.as_os_str()).unwrap_err();
            assert_eq!(error, Error::from_raw_os_error(ERROR_ALREADY_EXISTS));

            drop(child);
            assert_eq!(fs::read(&name).unwrap_err().kind(), io::ErrorKind::NotFound);
        }
    }
}
