//! Raw bindings to [Microsoft Detours](https://github.com/microsoft/Detours)
//! 4.0.1, a library that intercepts calls to Windows functions.
//!
//! The crate declares the functions whose names start with `Detour` in
//! `detours.h`, and the types they need, under their C names. The
//! [Detours API reference](https://github.com/microsoft/Detours/wiki/Reference)
//! documents most of them, and `detours.h` lists the rest. Constants and
//! macros from `detours.h` are not included. Windows types such as `HANDLE`
//! and `PVOID` come from [`winapi`](https://docs.rs/winapi/0.3).
//!
//! The build script compiles the Detours sources bundled with the crate and
//! links them statically, so no separate Detours installation is needed.
//!
//! The crate is empty on platforms other than Windows.
#![cfg(windows)]
#![no_std]
//!
//! # Hooking functions in the current process
//!
//! Changes are made in a transaction: call [`DetourTransactionBegin`], then
//! [`DetourUpdateThread`] for each thread to update, then [`DetourAttach`] or
//! [`DetourDetach`] for each function, then [`DetourTransactionCommit`]. These
//! return `NO_ERROR` (0) or a Win32 error code.
//!
//! `DetourAttach` takes a pointer to a variable holding the address of the
//! function to hook. The commit replaces that address with one that calls the
//! original function, so the variable has to stay valid while the hook is in
//! place, and the replacement function calls the original through it.
//!
//! # Loading a DLL into another process
//!
//! [`DetourCreateProcessWithDllExW`] starts a process with a DLL loaded.
//! [`DetourUpdateProcessWithDll`] adds DLLs to a process that was created
//! suspended. The DLL has to export a function with ordinal 1.
//!
//! [`DetourCopyPayloadToProcess`] copies data into the process, and
//! the DLL finds it with [`DetourFindPayloadEx`]. The DLL has to call
//! [`DetourRestoreAfterWith`] when it is loaded, to undo the changes Detours
//! made to the process's import table.
//!
//! # Safety
//!
//! Every function is `unsafe`. Pointers and handles have to meet the
//! requirements in the Detours reference, and a replacement function needs the
//! same signature and calling convention as the function it replaces.

#[expect(non_camel_case_types, non_snake_case, reason = "generated FFI bindings")]
#[expect(
    clippy::allow_attributes,
    reason = "can't use expect: wildcard_imports lint is unfulfilled in lib test mode"
)]
#[allow(clippy::wildcard_imports, reason = "generated FFI bindings use wildcard imports")]
#[rustfmt::skip] // generated code is formatted by prettyplease, not rustfmt
mod generated_bindings;

pub use generated_bindings::*;
