use core::{
    ffi::c_void,
    ptr::{self, NonNull},
};

use bitflags::bitflags;
use windows_sys::Win32::{
    Foundation::HANDLE,
    System::{
        Memory::{
            CreateFileMappingW, FILE_MAP_READ, FILE_MAP_WRITE, MEM_ADDRESS_REQUIREMENTS,
            MEM_COMMIT, MEM_EXTENDED_PARAMETER, MEM_EXTENDED_PARAMETER_0, MEM_EXTENDED_PARAMETER_1,
            MEM_RELEASE, MEM_RESERVE, MEMORY_MAPPED_VIEW_ADDRESS, MapViewOfFile,
            MemExtendedParameterAddressRequirements, PAGE_READWRITE, UnmapViewOfFile,
            VIRTUAL_ALLOCATION_TYPE, VirtualAlloc, VirtualFree,
        },
        Threading::GetCurrentProcess,
    },
};

use crate::{BorrowedHandle, CStr, OwnedHandle, Result, SecurityAttributes, Thin};

/// What pages may be used for.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
#[repr(u32)]
pub enum PageProtection {
    /// Reading and writing (`PAGE_READWRITE`).
    ReadWrite = PAGE_READWRITE,
}

bitflags! {
    /// What the memory from [`map_view_of_file`] may be used for.
    #[derive(Clone, Copy, Debug, Eq, PartialEq)]
    pub struct MappingAccess: u32 {
        /// Reading (`FILE_MAP_READ`).
        const READ = FILE_MAP_READ;
        /// Reading and writing (`FILE_MAP_WRITE`).
        const WRITE = FILE_MAP_WRITE;
    }

    /// What [`virtual_alloc`] does. Use both flags to get memory that can be
    /// accessed.
    #[derive(Clone, Copy, Debug, Eq, PartialEq)]
    pub struct AllocationType: u32 {
        /// Reserve a range of addresses (`MEM_RESERVE`).
        const RESERVE = MEM_RESERVE;
        /// Back the range with memory (`MEM_COMMIT`).
        const COMMIT = MEM_COMMIT;
    }
}

/// Allocates pages with `VirtualAlloc`, at an address the system chooses, and
/// returns the address.
///
/// Committed memory starts out as zeros. Release it with [`virtual_free`].
///
/// # Errors
///
/// Returns the error from `VirtualAlloc`.
pub fn virtual_alloc(
    size: usize,
    allocation_type: AllocationType,
    protection: PageProtection,
) -> Result<NonNull<c_void>> {
    // SAFETY: a system-chosen address cannot alias an existing allocation,
    // and Windows validates the size, allocation type, and protection.
    let address =
        unsafe { VirtualAlloc(ptr::null(), size, allocation_type.bits(), protection as u32) };
    NonNull::new(address).ok_or_else(crate::Error::last_os_error)
}

/// Releases everything that a [`virtual_alloc`] call allocated.
///
/// # Errors
///
/// Returns the error from `VirtualFree`.
///
/// # Safety
///
/// `address` must come from [`virtual_alloc`] and not have been released yet.
/// Nothing may use the memory afterwards.
pub unsafe fn virtual_free(address: NonNull<c_void>) -> Result<()> {
    // SAFETY: the caller guarantees that `address` is an unreleased region
    // base; releasing passes zero as the size.
    crate::windows::bool_result(unsafe { VirtualFree(address.as_ptr(), 0, MEM_RELEASE) })
}

/// A file mapped into memory, which is unmapped on drop. Returned by
/// [`map_view_of_file`] and [`MapViewOfFile3::call`].
///
/// Synchronizing access to the memory is up to the caller.
pub struct MappingView {
    ptr: core::ptr::NonNull<u8>,
}

// SAFETY: a view owns no thread-affine state. Synchronization of accesses to
// its shared bytes is the caller's responsibility.
unsafe impl Send for MappingView {}
// SAFETY: sharing the view does not itself access the mapped bytes.
unsafe impl Sync for MappingView {}

impl MappingView {
    /// Returns a pointer to the first byte. It is valid until the view is
    /// dropped.
    #[must_use]
    pub const fn as_ptr(&self) -> *mut u8 {
        self.ptr.as_ptr()
    }
}

impl Drop for MappingView {
    fn drop(&mut self) {
        // SAFETY: this is the complete view owned by `self` and is unmapped
        // exactly once.
        let _ = unsafe {
            UnmapViewOfFile(MEMORY_MAPPED_VIEW_ADDRESS {
                Value: self.ptr.as_ptr().cast::<c_void>(),
            })
        };
    }
}

/// Creates a mapping object for a file with `CreateFileMappingW`, to pass to
/// [`map_view_of_file`].
///
/// `maximum_size_high` and `maximum_size_low` are the two halves of the size.
/// If both are 0, the size is that of the file. The object has no name. With
/// `None` for `mapping_attributes`, child processes don't inherit the handle.
///
/// # Errors
///
/// Returns the error from `CreateFileMappingW`. An empty file can't be mapped
/// with a size of 0.
pub fn create_file_mapping(
    file: BorrowedHandle<'_>,
    mapping_attributes: Option<&SecurityAttributes>,
    protection: PageProtection,
    maximum_size_high: u32,
    maximum_size_low: u32,
) -> Result<OwnedHandle> {
    // There is no name parameter: if the name already exists,
    // `CreateFileMappingW` returns the existing object and only says so
    // through `GetLastError`, which this function doesn't return.
    let mapping_attributes = mapping_attributes.map_or(ptr::null(), SecurityAttributes::as_raw);

    // SAFETY: `file` keeps the opaque handle open. The optional security
    // attributes are either null or readable for the call. Windows validates
    // the handle's object type, protection, and sizes.
    let mapping = unsafe {
        CreateFileMappingW(
            file.as_raw_handle(),
            mapping_attributes,
            protection as u32,
            maximum_size_high,
            maximum_size_low,
            ptr::null(),
        )
    };
    if mapping.is_null() {
        return Err(crate::Error::last_os_error());
    }
    // SAFETY: `CreateFileMappingW` returned a valid, newly owned handle.
    Ok(unsafe { OwnedHandle::from_raw_handle(mapping) })
}

/// The signature of `MapViewOfFile3`.
type MapViewOfFile3Fn = unsafe extern "system" fn(
    file_mapping: HANDLE,
    process: HANDLE,
    base_address: *const c_void,
    offset: u64,
    view_size: usize,
    allocation_type: VIRTUAL_ALLOCATION_TYPE,
    page_protection: u32,
    extended_parameters: *mut MEM_EXTENDED_PARAMETER,
    parameter_count: u32,
) -> MEMORY_MAPPED_VIEW_ADDRESS;

/// The Windows function `MapViewOfFile3`, which exists since Windows 10 1803.
///
/// Get it from [`get_map_view_of_file3`]. To avoid looking it up again, keep the
/// value.
#[derive(Clone, Copy)]
pub struct MapViewOfFile3 {
    function: MapViewOfFile3Fn,
}

/// Looks up [`MapViewOfFile3`], or returns `None` on Windows versions before
/// Windows 10 1803.
///
/// This can be called from `DllMain`.
#[must_use]
pub fn get_map_view_of_file3() -> Option<MapViewOfFile3> {
    // Importing the function would keep the binary from loading on Windows
    // versions without it.
    //
    // This is safe under the loader lock. `kernelbase.dll` is loaded before
    // any other DLL's `DllMain` runs, and it implements the function instead
    // of forwarding it, so `GetProcAddress` doesn't load a DLL.
    let kernelbase = crate::windows::get_module_handle(crate::wide_cstr!("kernelbase.dll")).ok()?;
    // SAFETY: `kernelbase.dll` remains loaded for the lifetime of the process.
    let symbol = unsafe {
        crate::windows::get_proc_address(kernelbase, CStr::<Thin>::from(c"MapViewOfFile3"))
    }?;
    // SAFETY: `MapViewOfFile3` has exactly the signature of `MapViewOfFile3Fn`.
    let function =
        unsafe { core::mem::transmute::<*mut c_void, MapViewOfFile3Fn>(symbol.as_ptr()) };
    Some(MapViewOfFile3 { function })
}

impl MapViewOfFile3 {
    /// Maps `bytes_to_map` bytes of `mapping`, starting at `offset`, into the
    /// current process.
    ///
    /// The system chooses the address. With `lowest_address`, it is that
    /// address or a higher one.
    ///
    /// # Errors
    ///
    /// Returns the error from `MapViewOfFile3`, for example if there is no room
    /// above `lowest_address`.
    pub fn call(
        self,
        mapping: BorrowedHandle<'_>,
        protection: PageProtection,
        offset: u64,
        bytes_to_map: usize,
        lowest_address: Option<usize>,
    ) -> Result<MappingView> {
        let mut requirements = MEM_ADDRESS_REQUIREMENTS {
            LowestStartingAddress: ptr::without_provenance_mut(lowest_address.unwrap_or(0)),
            // Null means the highest address the process can use.
            HighestEndingAddress: ptr::null_mut(),
            // Zero means the allocation granularity.
            Alignment: 0,
        };
        let mut parameter = MEM_EXTENDED_PARAMETER {
            // The type occupies the low 8 bits.
            Anonymous1: MEM_EXTENDED_PARAMETER_0 {
                _bitfield: MemExtendedParameterAddressRequirements.cast_unsigned().into(),
            },
            Anonymous2: MEM_EXTENDED_PARAMETER_1 { Pointer: (&raw mut requirements).cast() },
        };
        let (parameters, parameter_count) =
            if lowest_address.is_some() { (&raw mut parameter, 1) } else { (ptr::null_mut(), 0) };
        // SAFETY: `self.function` is `MapViewOfFile3`. `mapping` keeps the
        // opaque handle open for the call, and `parameters` is null or points
        // at `parameter`, which points at `requirements`; both outlive the
        // call. A null base address makes the system choose a free range, so
        // the view cannot alias an existing allocation. Windows validates the
        // handle, offset, size, protection, and address range; any mismatch is
        // reported as a null result.
        let view = unsafe {
            (self.function)(
                mapping.as_raw_handle(),
                GetCurrentProcess(),
                ptr::null(),
                offset,
                bytes_to_map,
                0,
                protection as u32,
                parameters,
                parameter_count,
            )
        };
        let Some(ptr) = NonNull::new(view.Value.cast::<u8>()) else {
            return Err(crate::Error::last_os_error());
        };
        Ok(MappingView { ptr })
    }
}

/// Maps `bytes_to_map` bytes of `mapping` into the current process with
/// `MapViewOfFile`, or everything from the offset on if `bytes_to_map` is 0.
///
/// `file_offset_high` and `file_offset_low` are the two halves of the offset to
/// start at.
///
/// # Errors
///
/// Returns the error from `MapViewOfFile`.
pub fn map_view_of_file(
    mapping: BorrowedHandle<'_>,
    access: MappingAccess,
    file_offset_high: u32,
    file_offset_low: u32,
    bytes_to_map: usize,
) -> Result<MappingView> {
    // SAFETY: `mapping` keeps the opaque handle open for the call. Windows
    // verifies that it names a file-mapping object and validates the access,
    // offset, and size; any mismatch is reported as a null result.
    let view = unsafe {
        MapViewOfFile(
            mapping.as_raw_handle(),
            access.bits(),
            file_offset_high,
            file_offset_low,
            bytes_to_map,
        )
    };
    let Some(ptr) = core::ptr::NonNull::new(view.Value.cast::<u8>()) else {
        return Err(crate::Error::last_os_error());
    };
    Ok(MappingView { ptr })
}

#[cfg(test)]
mod tests {
    use windows_sys::Win32::Foundation::INVALID_HANDLE_VALUE;

    use super::*;

    const SIZE: u32 = 64 * 1024;

    fn pagefile_mapping() -> OwnedHandle {
        // SAFETY: `CreateFileMappingW` defines `INVALID_HANDLE_VALUE` as a
        // request for memory backed by the paging file.
        let pagefile = unsafe { BorrowedHandle::borrow_raw(INVALID_HANDLE_VALUE) };
        create_file_mapping(pagefile, None, PageProtection::ReadWrite, 0, SIZE).unwrap()
    }

    fn map_with_map_view_of_file3(lowest_address: Option<usize>) -> MappingView {
        let mapping = pagefile_mapping();
        let view = get_map_view_of_file3()
            .expect("Windows 10 1803 and later export MapViewOfFile3")
            .call(mapping.as_handle(), PageProtection::ReadWrite, 0, SIZE as usize, lowest_address)
            .unwrap();
        // SAFETY: the view is `SIZE` writable bytes that only this test uses.
        unsafe {
            view.as_ptr().add(SIZE as usize - 1).write(7);
            assert_eq!(view.as_ptr().add(SIZE as usize - 1).read(), 7);
        }
        view
    }

    #[test]
    fn map_view_of_file3_maps_at_or_above_the_lowest_address() {
        const LOWEST_ADDRESS: usize = 0x7000_0000_0000;

        let view = map_with_map_view_of_file3(Some(LOWEST_ADDRESS));
        assert!(view.as_ptr().addr() >= LOWEST_ADDRESS, "view at {:p}", view.as_ptr());
    }

    #[test]
    fn map_view_of_file3_maps_without_a_lowest_address() {
        let _view = map_with_map_view_of_file3(None);
    }
}
