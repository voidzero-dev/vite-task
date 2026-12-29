use std::{alloc::Allocator, fmt::Debug};

use fspy_os::{
    BorrowedHandle, Error, Fat, WideCStr,
    fs::{combine_paths_in, get_final_path_name_in},
};
use fspy_protocol::access::AccessMode;
use widestring::U16Str;
use winapi::{
    shared::ntdef::{HANDLE, POBJECT_ATTRIBUTES},
    um::winnt::ACCESS_MASK,
};

use crate::windows::winapi_utils::{access_mask_to_mode, get_u16_str};

/// The access to record, or `None` for one that isn't recorded.
pub trait ToAccessMode: Debug {
    unsafe fn to_access_mode(self) -> Option<AccessMode>;
}

impl ToAccessMode for AccessMode {
    unsafe fn to_access_mode(self) -> Option<AccessMode> {
        Some(self)
    }
}

impl ToAccessMode for ACCESS_MASK {
    unsafe fn to_access_mode(self) -> Option<AccessMode> {
        access_mask_to_mode(self)
    }
}

pub trait ToAbsolutePath {
    /// Calls `f` with the absolute path of this argument, or `None` if it has
    /// none that can be read. A path that has to be resolved is allocated in
    /// `allocator`.
    unsafe fn to_absolute_path<
        R,
        A: Allocator,
        F: FnOnce(Option<&U16Str>) -> winsafe::SysResult<R>,
    >(
        self,
        allocator: &A,
        f: F,
    ) -> winsafe::SysResult<R>;
}

impl ToAbsolutePath for HANDLE {
    unsafe fn to_absolute_path<
        R,
        A: Allocator,
        F: FnOnce(Option<&U16Str>) -> winsafe::SysResult<R>,
    >(
        self,
        allocator: &A,
        f: F,
    ) -> winsafe::SysResult<R> {
        // SAFETY: caller guarantees `self` stays open for the duration of the
        // intercepted call (or is a Win32 sentinel rejected by the kernel).
        let handle = unsafe { BorrowedHandle::borrow_raw(self.cast()) };
        let resolved = get_final_path_name_in(handle, allocator).ok();
        let resolved = resolved.as_ref().map(|p| U16Str::from_slice(p.as_units()));
        f(resolved)
    }
}

impl ToAbsolutePath for POBJECT_ATTRIBUTES {
    unsafe fn to_absolute_path<
        R,
        A: Allocator,
        F: FnOnce(Option<&U16Str>) -> winsafe::SysResult<R>,
    >(
        self,
        allocator: &A,
        f: F,
    ) -> winsafe::SysResult<R> {
        // SAFETY: dereferencing POBJECT_ATTRIBUTES to read ObjectName field from Windows API struct
        let fname_str = unsafe { (*self).ObjectName.as_ref() }.map_or_else(
            || U16Str::from_slice(&[]),
            |object_name| {
                // SAFETY: reading UNICODE_STRING fields from a valid OBJECT_ATTRIBUTES
                unsafe { get_u16_str(object_name) }
            },
        );
        let fname_slice = fname_str.as_slice();
        let is_absolute = fname_slice.first() == Some(&b'\\'.into()) // \...
        || fname_slice.get(1) == Some(&b':'.into()); // C:...

        if is_absolute {
            f(Some(fname_str))
        } else {
            // SAFETY: dereferencing POBJECT_ATTRIBUTES to read RootDirectory handle
            let root_handle = unsafe { (*self).RootDirectory };
            // SAFETY: `RootDirectory` stays open for the duration of the
            // intercepted call (or is null, which Windows rejects cleanly).
            let root_handle = unsafe { BorrowedHandle::borrow_raw(root_handle.cast()) };
            let Ok(root_dir) = get_final_path_name_in(root_handle, allocator) else {
                return f(None);
            };
            // If filename is empty, just use root_dir directly
            if fname_slice.is_empty() {
                return f(Some(U16Str::from_slice(root_dir.as_units())));
            }
            let Some(fname_cap) = fname_slice.len().checked_add(1) else {
                return Err(to_sys_error(Error::NOMEM));
            };
            let mut fname_buf = Vec::new_in(allocator);
            fname_buf.try_reserve_exact(fname_cap).map_err(|_| to_sys_error(Error::NOMEM))?;
            fname_buf.extend_from_slice(fname_slice);
            fname_buf.push(0);
            let relative_name = WideCStr::<Fat>::from_units_with_nul(&fname_buf)
                .expect("get_u16_str strips interior NULs and a trailing NUL was pushed");
            let abs_path = combine_paths_in(root_dir.as_c_str(), relative_name, allocator)
                .map_err(to_sys_error)?;
            f(Some(U16Str::from_slice(abs_path.as_units())))
        }
    }
}

const fn to_sys_error(error: Error) -> winsafe::co::ERROR {
    // SAFETY: every raw Windows error code is a valid `ERROR` value.
    unsafe { winsafe::co::ERROR::from_raw(error.raw_os_error()) }
}
