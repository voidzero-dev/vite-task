use core::{ffi::c_void, marker::PhantomData, mem::MaybeUninit, ptr::NonNull, slice};

use windows_sys::Win32::{
    Foundation::{ERROR_INVALID_DATA, HANDLE},
    Security::SECURITY_ATTRIBUTES,
    System::{
        LibraryLoader::{GetModuleHandleW, GetProcAddress},
        SystemInformation::IMAGE_FILE_MACHINE_UNKNOWN,
        Threading::{
            GetCurrentProcess, GetProcessInformation, IsWow64Process, PROCESS_MACHINE_INFORMATION,
            PROCESS_NAME_WIN32, ProcessMachineTypeInfo, QueryFullProcessImageNameW,
        },
    },
};

use crate::{CStr, Error, Fat, Result, Thin, WideCStr};

/// A raw Windows kernel handle.
pub type RawHandle = *mut c_void;

/// A borrowed Windows kernel handle.
///
/// Its lifetime is tied to the value that keeps the handle open. The sentinel
/// values `NULL` and `-1` are also permitted because some Win32 calls define
/// them as meaningful arguments.
#[derive(Clone, Copy)]
#[repr(transparent)]
pub struct BorrowedHandle<'handle> {
    handle: RawHandle,
    lifetime: PhantomData<&'handle OwnedHandle>,
}

/// An owned Windows kernel handle.
///
/// The handle is closed on drop, so sentinel values such as `NULL` and `-1`
/// are never permitted here.
#[repr(transparent)]
pub struct OwnedHandle {
    handle: RawHandle,
}

/// Opaque security attributes accepted by Win32 creation functions.
///
/// This type has no public constructor. Non-default security attributes will
/// remain unavailable to safe callers until their embedded security
/// descriptor can be represented safely.
#[repr(transparent)]
pub struct SecurityAttributes(SECURITY_ATTRIBUTES);

impl SecurityAttributes {
    pub(crate) const fn as_raw(&self) -> *const SECURITY_ATTRIBUTES {
        &raw const self.0
    }
}

impl BorrowedHandle<'_> {
    /// Borrows a raw handle.
    ///
    /// # Safety
    ///
    /// `handle` must be a valid open handle that remains open for the lifetime
    /// of the returned value, or a sentinel value (`NULL` or `-1`) that every
    /// call receiving the borrow defines as meaningful.
    #[must_use]
    pub const unsafe fn borrow_raw(handle: RawHandle) -> Self {
        Self { handle, lifetime: PhantomData }
    }

    /// Returns the raw handle without transferring ownership.
    #[must_use]
    pub const fn as_raw_handle(&self) -> RawHandle {
        self.handle
    }
}

impl OwnedHandle {
    /// Creates an owned handle after the caller has validated the raw value.
    ///
    /// # Safety
    ///
    /// `handle` must be a valid, uniquely owned handle that may be closed with
    /// `CloseHandle`.
    pub(crate) const unsafe fn from_raw_handle(handle: RawHandle) -> Self {
        Self { handle }
    }

    /// Borrows this handle.
    #[must_use]
    pub const fn as_handle(&self) -> BorrowedHandle<'_> {
        // SAFETY: `self` keeps the same valid handle open for the returned
        // borrow's lifetime.
        unsafe { BorrowedHandle::borrow_raw(self.handle) }
    }
}

// SAFETY: Windows kernel handles are process-scoped and may be moved between
// threads. Moving this value does not access the referenced kernel object.
unsafe impl Send for OwnedHandle {}
// SAFETY: as above; the borrow does not add thread affinity.
unsafe impl Send for BorrowedHandle<'_> {}
// SAFETY: sharing a handle value does not access the kernel object. Each
// operation is responsible for the synchronization required by that object.
unsafe impl Sync for OwnedHandle {}
// SAFETY: as above; sharing the borrowed value does not access the object.
unsafe impl Sync for BorrowedHandle<'_> {}

impl Drop for OwnedHandle {
    fn drop(&mut self) {
        // SAFETY: this type owns a valid handle and closes it exactly once.
        let _ = unsafe { windows_sys::Win32::Foundation::CloseHandle(self.handle) };
    }
}

/// Converts a Win32 `BOOL` result into a [`Result`].
///
/// As with [`crate::Error::last_os_error`], call this immediately after the
/// Win32 call whose result it receives.
///
/// # Errors
///
/// Returns the calling thread's last Win32 error when `result` is zero.
pub fn bool_result(result: i32) -> Result<()> {
    if result == 0 { Err(crate::Error::last_os_error()) } else { Ok(()) }
}

/// Returns a handle to the loaded module named by `name`.
///
/// This does not load the module or increment its loader reference count. The
/// returned handle must not be passed to `FreeLibrary`.
///
/// # Errors
///
/// Returns the Windows error reported when no matching loaded module exists.
#[expect(clippy::needless_pass_by_value, reason = "CStr is a borrowed value type")]
pub fn get_module_handle<R>(name: WideCStr<'_, R>) -> Result<NonNull<c_void>> {
    // SAFETY: `name` remains a valid NUL-terminated wide string for the call.
    let module = unsafe { GetModuleHandleW(name.as_ptr()) };
    NonNull::new(module).ok_or_else(crate::Error::last_os_error)
}

/// Resolves an exported symbol from an already-loaded module.
///
/// # Safety
///
/// `module` must be a valid handle to a module that remains loaded for the
/// duration of the call.
#[expect(clippy::needless_pass_by_value, reason = "CStr is a borrowed value type")]
#[must_use]
pub unsafe fn get_proc_address<R>(
    module: NonNull<c_void>,
    symbol: CStr<'_, R>,
) -> Option<NonNull<c_void>> {
    // SAFETY: caller guarantees `module` stays loaded for the call and
    // `symbol` is a valid NUL-terminated ANSI string.
    let proc = unsafe { GetProcAddress(module.as_ptr(), symbol.as_ptr()) }?;
    NonNull::new(proc as *mut c_void)
}

/// Returns a borrowed pseudo-handle representing the current process.
#[must_use]
pub fn current_process() -> BorrowedHandle<'static> {
    // SAFETY: `GetCurrentProcess` returns a pseudo-handle that remains valid
    // for the lifetime of the current process and must not be closed.
    unsafe { BorrowedHandle::borrow_raw(GetCurrentProcess()) }
}

/// Queries the target process's PE machine architecture (`IMAGE_FILE_MACHINE_*`)
/// via `GetProcessInformation(ProcessMachineTypeInfo)`.
///
/// Available on Windows 11 / Server 2022 and later.
///
/// # Errors
///
/// Returns the error reported by `GetProcessInformation`, for example when the
/// OS version does not support `ProcessMachineTypeInfo` or the handle lacks
/// `PROCESS_QUERY_LIMITED_INFORMATION` access.
pub fn get_process_machine(process: BorrowedHandle<'_>) -> Result<u16> {
    let mut info = PROCESS_MACHINE_INFORMATION::default();
    let info_size = u32::try_from(size_of::<PROCESS_MACHINE_INFORMATION>())
        .map_err(|_| Error::from_raw_os_error(ERROR_INVALID_DATA))?;
    // SAFETY: `process` keeps the opaque handle open for the call and `info` is
    // a writable `PROCESS_MACHINE_INFORMATION` buffer of `info_size` bytes.
    // Windows validates that `process` is a process handle with query access.
    bool_result(unsafe {
        GetProcessInformation(
            process.as_raw_handle(),
            ProcessMachineTypeInfo,
            (&raw mut info).cast(),
            info_size,
        )
    })?;
    Ok(info.ProcessMachine)
}

/// The signature of `IsWow64Process2`.
type IsWow64Process2Fn = unsafe extern "system" fn(
    hprocess: HANDLE,
    pprocessmachine: *mut u16,
    pnativemachine: *mut u16,
) -> i32;

/// `IsWow64Process2`, which `kernelbase.dll` exports from Windows 10 1709 /
/// Server 2019 on.
///
/// A value proves that this process has the function; only
/// [`get_is_wow64_process2`] creates one. The value is `Copy`, so callers can
/// keep it instead of looking it up again.
#[derive(Clone, Copy)]
pub struct IsWow64Process2 {
    function: IsWow64Process2Fn,
}

/// Looks [`IsWow64Process2`] up from `kernelbase.dll` at run time rather than
/// statically importing it, so binaries still load on Windows releases before
/// Windows 10 1709 / Server 2019.
///
/// Safe under the loader lock: `kernelbase.dll` is loaded in every Win32
/// process and implements `IsWow64Process2` directly without forwarding.
#[must_use]
pub fn get_is_wow64_process2() -> Option<IsWow64Process2> {
    let kernelbase = get_module_handle(crate::wide_cstr!("kernelbase.dll")).ok()?;
    let name = CStr::<Thin>::from(c"IsWow64Process2");
    // SAFETY: `kernelbase.dll` stays loaded for the lifetime of the process.
    let symbol = unsafe { get_proc_address(kernelbase, name) }?;
    // SAFETY: `kernelbase!IsWow64Process2` has the `IsWow64Process2Fn`
    // signature.
    let function =
        unsafe { core::mem::transmute::<*mut c_void, IsWow64Process2Fn>(symbol.as_ptr()) };
    Some(IsWow64Process2 { function })
}

impl IsWow64Process2 {
    /// Returns the resolved function pointer so callers can cache it in an
    /// atomic pointer without taking locks.
    #[must_use]
    pub fn into_raw(self) -> NonNull<c_void> {
        // SAFETY: `self.function` is a non-null function pointer returned by
        // `get_is_wow64_process2`.
        unsafe { NonNull::new_unchecked(self.function as *mut c_void) }
    }

    /// Reconstructs [`IsWow64Process2`] from a pointer returned by
    /// [`Self::into_raw`].
    ///
    /// # Safety
    ///
    /// `ptr` must have been returned by [`Self::into_raw`] in this process.
    #[must_use]
    pub unsafe fn from_raw(ptr: NonNull<c_void>) -> Self {
        // SAFETY: caller guarantees `ptr` came from `Self::into_raw`, which
        // holds a valid `IsWow64Process2Fn`.
        let function =
            unsafe { core::mem::transmute::<*mut c_void, IsWow64Process2Fn>(ptr.as_ptr()) };
        Self { function }
    }

    /// Calls `IsWow64Process2` and returns `(process_machine, native_machine)`.
    ///
    /// # Errors
    ///
    /// Returns the error reported by `IsWow64Process2`.
    pub fn call(self, process: BorrowedHandle<'_>) -> Result<(u16, u16)> {
        let mut process_machine = IMAGE_FILE_MACHINE_UNKNOWN;
        let mut native_machine = IMAGE_FILE_MACHINE_UNKNOWN;
        // SAFETY: `self.function` is `IsWow64Process2`, `process` keeps the
        // opaque handle open for the call, and both output pointers are
        // writable `u16`s. Windows validates the handle's type and access.
        bool_result(unsafe {
            (self.function)(
                process.as_raw_handle(),
                &raw mut process_machine,
                &raw mut native_machine,
            )
        })?;
        Ok((process_machine, native_machine))
    }
}

/// Calls `IsWow64Process` to determine whether `process` is running under WOW64.
///
/// # Errors
///
/// Returns the error reported by `IsWow64Process`.
pub fn is_wow64_process(process: BorrowedHandle<'_>) -> Result<bool> {
    let mut is_wow64: i32 = 0;
    // SAFETY: `process` keeps the opaque handle open for the call and
    // `is_wow64` is a valid writable `BOOL`. Windows validates the handle's
    // object type and query access.
    bool_result(unsafe { IsWow64Process(process.as_raw_handle(), &raw mut is_wow64) })?;
    Ok(is_wow64 != 0)
}

/// Queries the full Win32 executable image path of `process` into `buf`.
///
/// The returned wide C string borrows the initialized prefix of `buf`,
/// including its terminating NUL.
///
/// This function performs one `QueryFullProcessImageNameW` call and does not
/// retry when `buf` is too small.
///
/// # Errors
///
/// Returns [`Error::INSUFFICIENT_BUFFER`] when `buf` cannot hold the path and
/// its terminating NUL, or the error reported by `QueryFullProcessImageNameW`.
pub fn query_process_image_name<'buf>(
    process: BorrowedHandle<'_>,
    buf: &'buf mut [MaybeUninit<u16>],
) -> Result<WideCStr<'buf, Fat>> {
    if buf.is_empty() {
        return Err(Error::INSUFFICIENT_BUFFER);
    }
    let cap = buf.len();
    let mut size = u32::try_from(cap).unwrap_or(u32::MAX);
    // SAFETY: `process` keeps the opaque handle open for the call, `buf` is
    // writable for at least `size` UTF-16 code units, and `size` is writable.
    // Windows validates that `process` is a process handle with query access.
    bool_result(unsafe {
        QueryFullProcessImageNameW(
            process.as_raw_handle(),
            PROCESS_NAME_WIN32,
            buf.as_mut_ptr().cast(),
            &raw mut size,
        )
    })?;
    let written = usize::try_from(size).map_err(|_| Error::INSUFFICIENT_BUFFER)?;
    let len_with_nul =
        written.checked_add(1).filter(|&n| n <= cap).ok_or(Error::INSUFFICIENT_BUFFER)?;
    // SAFETY: `QueryFullProcessImageNameW` initialized `written` UTF-16 code
    // units followed by a terminating NUL within `buf`.
    let units = unsafe { slice::from_raw_parts(buf.as_ptr().cast::<u16>(), len_with_nul) };
    WideCStr::<Fat>::from_units_with_nul(units)
        .ok_or_else(|| Error::from_raw_os_error(ERROR_INVALID_DATA))
}

#[cfg(test)]
mod tests {
    use std::{ffi::OsString, os::windows::ffi::OsStringExt as _};

    use super::*;

    #[test]
    fn finds_a_loaded_system_module() {
        let module = get_module_handle(crate::wide_cstr!("kernel32.dll")).unwrap();
        // SAFETY: `kernel32.dll` stays loaded for the process lifetime.
        let present = unsafe { get_proc_address(module, CStr::<Thin>::from(c"GetCurrentProcess")) };
        assert!(present.is_some());
        // SAFETY: `kernel32.dll` stays loaded for the process lifetime.
        let missing =
            unsafe { get_proc_address(module, CStr::<Thin>::from(c"NoSuchExportInKernel32")) };
        assert!(missing.is_none());
    }

    #[test]
    fn probes_current_process_architecture() {
        let current = current_process();
        if let Ok(machine) = get_process_machine(current) {
            assert_ne!(machine, IMAGE_FILE_MACHINE_UNKNOWN);
        }
        if let Some(wow64_2) = get_is_wow64_process2() {
            let (_process_machine, native_machine) = wow64_2.call(current).unwrap();
            assert_ne!(native_machine, IMAGE_FILE_MACHINE_UNKNOWN);
        }
        let _ = is_wow64_process(current).unwrap();
    }

    #[test]
    fn queries_current_process_image_name() {
        let mut empty = [];
        assert_eq!(
            query_process_image_name(current_process(), &mut empty).err(),
            Some(Error::INSUFFICIENT_BUFFER)
        );

        let mut tiny = [MaybeUninit::uninit(); 4];
        assert_eq!(
            query_process_image_name(current_process(), &mut tiny).err(),
            Some(Error::INSUFFICIENT_BUFFER)
        );

        let mut buf = vec![MaybeUninit::uninit(); 32_768];
        let path = query_process_image_name(current_process(), &mut buf).unwrap();
        assert_ne!(path.as_units(), [] as [u16; 0]);
        assert_eq!(path.as_units_with_nul().last(), Some(&0));

        let actual = OsString::from_wide(path.as_units());
        let actual_text = actual.to_string_lossy();
        let actual_name = actual_text.rsplit('\\').next().unwrap();
        let expected = std::env::current_exe().unwrap();
        let expected_name = expected.file_name().unwrap().to_string_lossy();
        assert!(
            actual_name.eq_ignore_ascii_case(&expected_name),
            "expected image name ending in {expected_name}, got {actual_text}"
        );
    }
}
