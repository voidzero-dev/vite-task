# fspy_ipc_str

A platform-native string type for lossless, zero-copy IPC.

`IpcStr` is a `#[repr(transparent)]` newtype over `[u8]` that represents OS strings losslessly:

- **Unix**: raw bytes (same as `OsStr`)
- **Windows**: UTF-8 when the string is valid UTF-16, which is nearly always, so it borrows as an `OsStr` without decoding. A string with an unpaired surrogate is `0xFF`, which never starts valid UTF-8, followed by its UTF-16LE code units. Every string has exactly one encoding, and reading one checks it.

## Why not `OsStr`?

`OsStr` requires valid UTF-8 for serialization. `IpcStr` can be serialized/deserialized losslessly regardless of encoding, with zero-copy support via wincode's `SchemaRead`.

## Limitations

**Not portable across platforms.** The binary representation of an `IpcStr` is platform-specific. Deserializing an `IpcStr` that was serialized on a different platform gives garbage data or an error, but is not unsafe.

This type is designed for same-platform IPC (e.g., shared memory between a parent process and its children), not for cross-platform data exchange or persistent storage. For portable paths, use UTF-8 strings instead.

## Usage

```rust
use fspy_ipc_str::IpcStr;

// Unix: borrow raw bytes
#[cfg(unix)]
let s: &IpcStr = IpcStr::from_bytes(b"/tmp/foo");

// Windows: encode UTF-16 code units into a buffer
#[cfg(windows)]
let mut buf = allocator_api2::vec::Vec::new();
#[cfg(windows)]
let s: &IpcStr = IpcStr::encode_wide_in(&[0x0048, 0x0069], &mut buf)?; // "Hi"

// Convert back to OsStr/OsString
let os = s.to_cow_os_str();
```
