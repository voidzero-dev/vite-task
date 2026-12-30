//! Versions from file IDs, sizes and times.

use std::{
    fs::{File, Metadata, OpenOptions},
    mem::{self, MaybeUninit},
    os::windows::{ffi::OsStrExt as _, fs::OpenOptionsExt as _, io::AsRawHandle as _},
    path::{Component, Prefix},
    sync::LazyLock,
};

use vt_path::AbsolutePath;
use winapi::{
    shared::minwindef::{BOOL, DWORD, ULONG},
    um::{
        fileapi::{FILE_BASIC_INFO, FILE_ID_INFO, FILE_STANDARD_INFO},
        libloaderapi::{GetModuleHandleW, GetProcAddress},
        minwinbase::{FILE_INFO_BY_HANDLE_CLASS, FileBasicInfo, FileIdInfo, FileStandardInfo},
        winbase::{FILE_FLAG_BACKUP_SEMANTICS, GetFileInformationByHandleEx},
        winnt::{
            FILE_ATTRIBUTE_REPARSE_POINT, FILE_ID_128, FILE_READ_ATTRIBUTES, LARGE_INTEGER,
            LPCWSTR, PVOID,
        },
    },
};
use wincode::{SchemaRead, SchemaWrite};

/// Some changes that keep the size can still go unnoticed:
///
/// - The second of two writes within one tick of the clock, if the file is read
///   between them.
/// - A write through a memory map, because NTFS and `ReFS` don't promise to
///   update either time for one.
///
/// On a network drive, any change from another computer can go unnoticed while
/// this one still has the metadata cached.
#[derive(Debug, Clone, Copy, PartialEq, Eq, SchemaWrite, SchemaRead)]
pub(super) struct Version {
    volume: u64,
    /// Tells a file from one moved over it.
    file_id: [u8; 16],
    size: i64,
    /// When the content was last written, which programs can set.
    modified: i64,
    /// When the content or the metadata last changed.
    changed: i64,
}

impl Version {
    pub(super) const fn is_older_than(&self, later: &Self) -> bool {
        self.volume == later.volume && self.changed < later.changed
    }
}

pub(super) fn of_file(file: &File) -> Option<Version> {
    // SAFETY: each class is paired with the struct Windows fills for it.
    let (id, basic, standard) = unsafe {
        (
            query::<FILE_ID_INFO>(file, FileIdInfo)?,
            query::<FILE_BASIC_INFO>(file, FileBasicInfo)?,
            query::<FILE_STANDARD_INFO>(file, FileStandardInfo)?,
        )
    };
    from_info(
        id.VolumeSerialNumber,
        &id.FileId,
        standard.EndOfFile,
        basic.LastWriteTime,
        basic.ChangeTime,
    )
}

/// Windows 11 24H2 and Windows Server 2025 look a path up without opening
/// it. Older versions, and paths that end in a link, need a handle, but one
/// that only reads the metadata.
pub(super) fn of_path(path: &AbsolutePath) -> Option<Version> {
    of_path_unopened(path).or_else(|| {
        let file = OpenOptions::new()
            .access_mode(FILE_READ_ATTRIBUTES)
            .custom_flags(FILE_FLAG_BACKUP_SEMANTICS)
            .open(path.as_path())
            .ok()?;
        of_file(&file)
    })
}

pub(super) fn with_metadata(path: &AbsolutePath) -> Option<(Metadata, Option<Version>)> {
    // The version first: it must not be of a later change than the metadata.
    let version = of_path(path);
    let metadata = std::fs::symlink_metadata(path.as_path()).ok()?;
    let version = version.filter(|_| metadata.is_file());
    Some((metadata, version))
}

/// Only for paths on a drive of this computer. A network drive resolves to a
/// `\\?\UNC\` path, even if it has a letter.
pub(super) fn can_be_kept(path: &AbsolutePath) -> bool {
    std::fs::canonicalize(path.as_path()).is_ok_and(|path| {
        matches!(
            path.components().next(),
            Some(Component::Prefix(prefix)) if matches!(prefix.kind(), Prefix::VerbatimDisk(_))
        )
    })
}

/// # Safety
///
/// `T` must be the struct that `GetFileInformationByHandleEx` fills for
/// `class`.
unsafe fn query<T>(file: &File, class: FILE_INFO_BY_HANDLE_CLASS) -> Option<T> {
    let mut info = MaybeUninit::<T>::uninit();
    // SAFETY: the handle is open for the call, and the buffer is `T`'s size.
    let succeeded = unsafe {
        GetFileInformationByHandleEx(
            file.as_raw_handle().cast(),
            class,
            info.as_mut_ptr().cast(),
            DWORD::try_from(size_of::<T>()).ok()?,
        )
    };
    // SAFETY: the call succeeded, so it filled `info`, a `T` as the caller
    // guarantees.
    (succeeded != 0).then(|| unsafe { info.assume_init() })
}

fn from_info(
    volume: u64,
    file_id: &FILE_ID_128,
    size: LARGE_INTEGER,
    modified: LARGE_INTEGER,
    changed: LARGE_INTEGER,
) -> Option<Version> {
    // SAFETY: every bit pattern of a `LARGE_INTEGER` is a valid `i64`.
    let quad = |value: LARGE_INTEGER| unsafe { *value.QuadPart() };
    // The file system doesn't record change times. FAT doesn't.
    if quad(changed) == 0 {
        return None;
    }
    Some(Version {
        volume,
        file_id: file_id.Identifier,
        size: quad(size),
        modified: quad(modified),
        changed: quad(changed),
    })
}

/// `FILE_STAT_BASIC_INFORMATION`, which `winapi` doesn't declare.
#[repr(C)]
struct FileStatBasicInformation {
    file_id: LARGE_INTEGER,
    creation_time: LARGE_INTEGER,
    last_access_time: LARGE_INTEGER,
    last_write_time: LARGE_INTEGER,
    change_time: LARGE_INTEGER,
    allocation_size: LARGE_INTEGER,
    end_of_file: LARGE_INTEGER,
    file_attributes: ULONG,
    reparse_tag: ULONG,
    number_of_links: ULONG,
    device_type: ULONG,
    device_characteristics: ULONG,
    reserved: ULONG,
    volume_serial_number: LARGE_INTEGER,
    file_id_128: FILE_ID_128,
}

/// `FileStatBasicByNameInfo` of `FILE_INFO_BY_NAME_CLASS`.
const FILE_STAT_BASIC_BY_NAME_INFO: u32 = 3;

type GetFileInformationByName = unsafe extern "system" fn(LPCWSTR, u32, PVOID, ULONG) -> BOOL;

/// `None` where Windows doesn't have it.
static GET_FILE_INFORMATION_BY_NAME: LazyLock<Option<GetFileInformationByName>> =
    LazyLock::new(|| {
        let module: Vec<u16> = "api-ms-win-core-file-l2-1-4.dll\0".encode_utf16().collect();
        // SAFETY: both names end with a NUL.
        let function = unsafe {
            let module = GetModuleHandleW(module.as_ptr());
            if module.is_null() {
                return None;
            }
            GetProcAddress(module, c"GetFileInformationByName".as_ptr())
        };
        // SAFETY: this is the signature Windows documents for the function.
        (!function.is_null()).then(|| unsafe {
            mem::transmute::<winapi::shared::minwindef::FARPROC, GetFileInformationByName>(function)
        })
    });

/// The version of the file at `path`, looked up without opening it, or
/// `None` if that's not possible.
fn of_path_unopened(path: &AbsolutePath) -> Option<Version> {
    let get_file_information_by_name = (*GET_FILE_INFORMATION_BY_NAME)?;
    // Unlike `std::fs`, this function doesn't take long paths unless
    // they're verbatim.
    let path: Vec<u16> =
        path.to_verbatim()?.as_path().as_os_str().encode_wide().chain([0]).collect();
    let mut info = MaybeUninit::<FileStatBasicInformation>::zeroed();
    // SAFETY: the path ends with a NUL, and the buffer is the struct that
    // Windows fills for this class.
    let succeeded = unsafe {
        get_file_information_by_name(
            path.as_ptr(),
            FILE_STAT_BASIC_BY_NAME_INFO,
            info.as_mut_ptr().cast(),
            ULONG::try_from(size_of::<FileStatBasicInformation>()).ok()?,
        )
    };
    if succeeded == 0 {
        return None;
    }
    // SAFETY: every field is made of integers. `zeroed` initialized them all,
    // since Windows may leave `reserved` alone.
    let info = unsafe { info.assume_init() };
    // This describes the link itself, not the file it leads to.
    if info.file_attributes & FILE_ATTRIBUTE_REPARSE_POINT != 0 {
        return None;
    }
    // SAFETY: every bit pattern of a `LARGE_INTEGER` is a valid `i64`.
    let volume = unsafe { *info.volume_serial_number.QuadPart() };
    from_info(
        volume.cast_unsigned(),
        &info.file_id_128,
        info.end_of_file,
        info.last_write_time,
        info.change_time,
    )
}
