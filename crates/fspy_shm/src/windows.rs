//! The Windows implementation. A file has to be marked sparse before its length
//! is set, or NTFS allocates disk space for all of it.

#[cfg(test)]
use std::{fs::File, io, os::windows::io::AsRawHandle as _};

use fspy_nostd::{
    BorrowedHandle, OsCStr, Result, Thin,
    fs::{
        CreationDisposition, FileAccess, FileOptions, FileShare, set_end_of_file, set_posix_delete,
        set_sparse,
    },
    mm::{MappingAccess, PageProtection},
};
#[cfg(test)]
use windows_sys::Win32::Storage::FileSystem::{
    FILE_STANDARD_INFO, FileStandardInfo, GetFileInformationByHandleEx,
};

/// The top of Cygwin's mmap arena (`MMAP_STORAGE_HIGH` in
/// `winsup/cygwin/local_includes/memory_layout.h`). Everything Cygwin places
/// at a fixed address, from the executable at `0x100400000` up through the
/// arena, lies below it, and user space continues to `0x7FFF_FFFE_FFFF`.
pub const ABOVE_CYGWIN_FIXED_LAYOUT: usize = 0x7000_0000_0000;

const SHARE_ALL: FileShare = FileShare::READ.union(FileShare::WRITE).union(FileShare::DELETE);

/// Shared memory that was created or opened, but isn't mapped by itself.
///
/// Call [`map`](Self::map) to access the bytes. Mappings don't need the handle,
/// so it can be dropped once they exist.
pub struct ShmHandle {
    file: fspy_nostd::OwnedHandle,
    size: usize,
}

/// The bytes of the shared memory, mapped into this process for reading and
/// writing.
///
/// The bytes stay mapped until this is dropped, even after the [`ShmHandle`] is
/// dropped and the file is removed. Synchronizing access to them is up to the
/// caller.
pub struct Mapping {
    view: fspy_nostd::mm::MappingView,
    len: usize,
}

/// Creates a file at `path` as `size` bytes of shared memory, all zero, and
/// returns a handle to it.
///
/// Nothing may exist at `path` yet. Other processes pass the same path to
/// [`open`], so make it absolute if they may have another current directory.
/// Paths go to Windows unchanged: one of `MAX_PATH` (260) characters or more
/// has to start with `\\?\`, unless the process has long paths enabled.
///
/// The file gets its permissions from its directory. In the user's temporary
/// directory, other users can't open it.
///
/// The file is sparse, so only the parts that are written take disk space.
///
/// A `size` of zero is accepted, but [`map`](ShmHandle::map) then fails.
///
/// # Errors
///
/// Returns the error from creating the file or setting its size. Volumes
/// without sparse files, such as FAT32, are not supported and fail here. If
/// setting the size fails, the file is removed again.
pub fn create(path: OsCStr<'_, Thin>, size: usize) -> Result<ShmHandle> {
    let file = open_file(
        path,
        FileAccess::GENERIC_READ | FileAccess::GENERIC_WRITE,
        CreationDisposition::CreateNew,
        // Ask Windows to keep the data in memory when it can. Opening the
        // reparse point itself makes a link planted at the fresh path fail
        // instead of redirecting the file, as std does for `create_new`.
        FileOptions::TEMPORARY | FileOptions::OPEN_REPARSE_POINT,
    )?;

    // A size above `i64::MAX` turns negative here, and Windows rejects a
    // negative end of file with its own error.
    if let Err(error) = size_backing_file(file.as_handle(), (size as u64).cast_signed()) {
        // Do not hand the caller an unusable partial file to clean up.
        let _ = remove(path);
        return Err(error);
    }

    Ok(ShmHandle { file, size })
}

fn size_backing_file(file: BorrowedHandle<'_>, len: i64) -> Result<()> {
    // NTFS allocates clusters for the whole logical size unless the file is
    // marked sparse first, which would turn the capacity into real disk usage.
    // Volumes without sparse-file support fail here.
    set_sparse(file)?;
    // Every byte reads as zero because the file is all holes.
    set_end_of_file(file, len)
}

/// Opens the shared memory that [`create`] made at `path`, with its current
/// contents.
///
/// This doesn't check that the file came from `create`.
///
/// # Errors
///
/// Returns the error from opening the file or reading its size. After
/// [`remove`], that is [`Error::NOENT`](fspy_nostd::Error::NOENT).
pub fn open(path: OsCStr<'_, Thin>) -> Result<ShmHandle> {
    let file = open_file(
        path,
        FileAccess::GENERIC_READ | FileAccess::GENERIC_WRITE,
        CreationDisposition::OpenExisting,
        FileOptions::empty(),
    )?;
    // If another process shrinks the file before `map`, mapping fails. Once
    // the file is mapped, Windows refuses to shrink it.
    //
    // A regular file's size is never negative.
    let size =
        crate::file_size_to_len(fspy_nostd::fs::get_file_size(file.as_handle())?.cast_unsigned());
    Ok(ShmHandle { file, size })
}

fn open_file(
    path: OsCStr<'_, Thin>,
    access: FileAccess,
    disposition: CreationDisposition,
    options: FileOptions,
) -> Result<fspy_nostd::OwnedHandle> {
    fspy_nostd::fs::create_file(path, access, SHARE_ALL, None, disposition, options, None)
}

/// Removes the file at `path`, so that [`open`] fails from now on.
///
/// Existing [`ShmHandle`]s and [`Mapping`]s keep working in every process, and
/// the memory is freed when the last of them is dropped.
///
/// This needs NTFS and Windows 10 1809 or later.
///
/// # Errors
///
/// Returns the error from removing the file.
pub fn remove(path: OsCStr<'_, Thin>) -> Result<()> {
    // Opening the reparse point itself removes a link rather than its target.
    let file = open_file(
        path,
        FileAccess::DELETE,
        CreationDisposition::OpenExisting,
        FileOptions::OPEN_REPARSE_POINT,
    )?;
    // POSIX delete removes the name as soon as `file` closes below, while
    // existing handles keep working until they are dropped:
    // https://learn.microsoft.com/en-us/windows-hardware/drivers/ddi/ntddk/ns-ntddk-_file_disposition_information_ex
    // So do mapped views, which keep the file open:
    // https://learn.microsoft.com/en-us/windows/win32/api/memoryapi/nf-memoryapi-createfilemappingw
    set_posix_delete(file.as_handle())
}

impl ShmHandle {
    /// Maps the shared memory into this process.
    ///
    /// Each call makes another mapping of the same bytes.
    ///
    /// # Errors
    ///
    /// Returns the error from mapping the file. Mapping fails if the file is
    /// empty or there is no room for it in the address space.
    pub fn map(&self) -> Result<Mapping> {
        let len = self.size;
        // Default security attributes create a non-inheritable mapping object.
        // Both maximum-size halves are zero, so Windows uses the current file
        // size and rejects an empty file with its own error.
        let mapping = fspy_nostd::mm::create_file_mapping(
            self.file.as_handle(),
            None,
            PageProtection::ReadWrite,
            0,
            0,
        )?;
        // Keep the view out of every range an MSYS2/Cygwin process maps at a
        // fixed address. The injected DLL maps it before msys-2.0.dll starts,
        // and a 4 GiB view placed by the system lands on Cygwin's shared
        // regions, so `sh.exe` dies with Win32 error 487 (vite-task#830).
        let above_cygwin = fspy_nostd::mm::get_map_view_of_file3().and_then(|map_view_of_file3| {
            map_view_of_file3
                .call(
                    mapping.as_handle(),
                    PageProtection::ReadWrite,
                    0,
                    len,
                    Some(ABOVE_CYGWIN_FIXED_LAYOUT),
                )
                .ok()
        });
        let view = match above_cygwin {
            Some(view) => view,
            // Before Windows 10 1803 there is no `MapViewOfFile3`. A failure
            // above Cygwin's layout, such as a 64-bit process linked without
            // `/LARGEADDRESSAWARE`, rarely leaves room lower down either, but
            // letting the system choose costs nothing and keeps the old
            // behavior.
            None => fspy_nostd::mm::map_view_of_file(
                mapping.as_handle(),
                MappingAccess::READ | MappingAccess::WRITE,
                0,
                0,
                len,
            )?,
        };
        // The view remains valid after its mapping-object handle closes.
        Ok(Mapping { view, len })
    }
}

#[expect(clippy::len_without_is_empty, reason = "shared-memory mappings are always non-empty")]
impl Mapping {
    /// Returns the length in bytes, which is never zero. It is the size of the
    /// file when it was created or opened.
    #[must_use]
    pub const fn len(&self) -> usize {
        self.len
    }

    /// Returns a pointer to the first byte.
    ///
    /// It is aligned to the page size and can be used to read and write
    /// [`len`](Self::len) bytes until the mapping is dropped.
    #[must_use]
    pub const fn as_ptr(&self) -> *mut u8 {
        self.view.as_ptr()
    }

    /// Returns the bytes as a slice.
    ///
    /// # Safety
    ///
    /// No thread in any process may write to the bytes while the slice is
    /// borrowed.
    #[must_use]
    pub const unsafe fn as_slice(&self) -> &[u8] {
        // SAFETY: The mapping is valid for its full length, which fits the
        // virtual address space and is therefore far below the `isize::MAX`
        // slice bound on every supported 64-bit target, and the caller
        // guarantees that it is not mutated while the slice is borrowed.
        unsafe { core::slice::from_raw_parts(self.as_ptr().cast_const(), self.len()) }
    }
}

/// Returns the backing file's logical size and allocated byte count.
#[cfg(test)]
pub fn file_sizes(file: &File) -> io::Result<(u64, u64)> {
    let mut info = FILE_STANDARD_INFO::default();
    let info_size = u32::try_from(std::mem::size_of::<FILE_STANDARD_INFO>())
        .map_err(|_| io::Error::other("file size information is too large"))?;
    // SAFETY: `file` keeps its handle open and `info` is a writable
    // `FILE_STANDARD_INFO` buffer of exactly `info_size` bytes. Windows
    // validates that the handle supports this information class.
    let result = unsafe {
        GetFileInformationByHandleEx(
            file.as_raw_handle().cast(),
            FileStandardInfo,
            (&raw mut info).cast(),
            info_size,
        )
    };
    if result == 0 {
        return Err(io::Error::last_os_error());
    }

    let logical_size = u64::try_from(info.EndOfFile)
        .map_err(|_| io::Error::other("file has a negative logical size"))?;
    let allocated_size = u64::try_from(info.AllocationSize)
        .map_err(|_| io::Error::other("file has a negative allocated size"))?;
    Ok((logical_size, allocated_size))
}
