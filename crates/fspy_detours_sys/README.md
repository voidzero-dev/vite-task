# fspy_detours_sys

Raw Rust bindings to [Microsoft Detours](https://github.com/microsoft/Detours) 4.0.1, a library that intercepts calls to Windows functions. Use it to replace a function in the current process, or to start a process with your DLL loaded.

This replaces `Sleep` with a function that returns at once:

```rust
use fspy_detours_sys::{
    DetourAttach, DetourTransactionBegin, DetourTransactionCommit, DetourUpdateThread,
};
use winapi::{
    shared::minwindef::DWORD,
    um::{processthreadsapi::GetCurrentThread, synchapi::Sleep, winnt::PVOID},
};

// Detours updates this to an address that calls the original `Sleep`.
static mut ORIGINAL_SLEEP: PVOID = Sleep as PVOID;

unsafe extern "system" fn no_sleep(_milliseconds: DWORD) {}

fn main() {
    unsafe {
        assert_eq!(DetourTransactionBegin(), 0);
        assert_eq!(DetourUpdateThread(GetCurrentThread()), 0);
        assert_eq!(DetourAttach(&raw mut ORIGINAL_SLEEP, no_sleep as PVOID), 0);
        assert_eq!(DetourTransactionCommit(), 0);

        Sleep(60_000);
    }
}
```

The functions keep their C names, and most are documented in the [Detours API reference](https://github.com/microsoft/Detours/wiki/Reference). Windows types come from [`winapi`](https://docs.rs/winapi/0.3) 0.3, so handles from `windows-sys` or `windows` need a cast.

## Requirements

Rust 1.100 or later. The build script compiles Detours from the sources bundled with the crate and links it statically, which needs a C++ compiler for the Windows target, such as the MSVC build tools. x86-64 and ARM64 are tested.

On other platforms the crate builds, but is empty.

## Stability

This is a support crate for [fspy](https://github.com/voidzero-dev/vite-task/tree/main/crates/fspy), the file access tracker behind `vp run`. Its API may change between releases.

Detours is copyright Microsoft Corporation and distributed under the [MIT license](https://github.com/microsoft/Detours/blob/main/LICENSE).
