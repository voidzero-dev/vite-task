# fspy_ipc_str

`IpcStr` is an OS string that can be sent to another process on the same machine and read there without copying.

`OsStr` and `Path` can hold text that isn't valid Unicode, so converting them to `str` before sending can fail or lose data. `IpcStr` keeps every string exactly as it was. It implements `SchemaWrite` and `SchemaRead` from [wincode](https://docs.rs/wincode/0.6) 0.6.

```rust
use std::ffi::OsStr;

use fspy_ipc_str::IpcStr;

let sent = Box::<IpcStr>::from(OsStr::new("/tmp/foo"));
let bytes = wincode::serialize(&sent)?;

// In the receiving process. `received` borrows from `bytes`.
let received: &IpcStr = wincode::deserialize(&bytes)?;
assert_eq!(received.to_cow_os_str(), OsStr::new("/tmp/foo"));
```

Unix and Windows encode strings differently. Use `IpcStr` between processes on one machine. Don't write it to files that another OS may read, or send it to a machine running another OS.

## Requirements

Rust 1.100 or later, on Unix or Windows. The crate also builds without `std` for targets whose `target_os` is `none`, where it encodes strings as on Unix.

The optional `fspy_nostd` feature adds `IpcStr::to_os_c_string_in`, which makes a NUL-terminated string to pass to system calls. It supports Linux, macOS and Windows.

## Stability

This is a support crate for [fspy](https://github.com/voidzero-dev/vite-task/tree/main/crates/fspy), the file access tracker behind `vp run`. Its API may change between releases.
