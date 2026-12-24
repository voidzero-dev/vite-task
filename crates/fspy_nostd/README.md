# fspy_nostd

System calls, C strings, and OS-backed allocators for code that can't use `std` or the global allocator. That includes signal handlers, the child of `fork()` in a multithreaded process, `DllMain`, code that runs before `main`, and Linux programs that don't link libc.

It has wrappers for opening, reading and inspecting files, memory mappings, and the process's arguments and environment. On Windows it also looks up loaded modules and inspects processes. By default, functions that return data write it to a buffer you pass in and the crate never allocates. Enabling the `alloc` feature adds owned C strings (`CString`, `OsCString`), bump allocators backed directly by the operating system (`page_bump`, `pooled_bump`, `PageAllocator`), and allocating `*_in` wrappers that take an explicit `Allocator`.

This reads a file on Linux or macOS:

```rust
use fspy_nostd::{
    CStr, CWD, Thin,
    fs::{Mode, OFlags, openat},
    io::read,
};

fn read_hosts(buffer: &mut [u8]) -> fspy_nostd::Result<usize> {
    let path = CStr::<Thin>::from(c"/etc/hosts");
    let file = openat(CWD, path, OFlags::RDONLY | OFlags::CLOEXEC, Mode::empty())?;
    read(file.as_fd(), buffer)
}
```

It only covers the calls and flags that fspy uses. For a general-purpose library, look at [rustix](https://docs.rs/rustix) or [windows-sys](https://docs.rs/windows-sys).

## Requirements

Rust 1.100 or later, on Linux, macOS or Windows. x86-64 and ARM64 are tested.

The crate also builds for targets whose `target_os` is `none`, such as `x86_64-unknown-none`. It makes Linux system calls there, so use it only for code that runs in a Linux process, not for kernels or firmware.

## Stability

This is a support crate for [fspy](https://github.com/voidzero-dev/vite-task/tree/main/crates/fspy), the file access tracker behind `vp run`. Its API may change between releases.
