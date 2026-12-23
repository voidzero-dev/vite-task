# fspy_shm

Shares memory between processes through a file. One process creates the file, others open it by its path, and all of them map the same bytes.

The file is sparse: it takes disk space only for the parts that are written, so you can create a mapping of several gigabytes and use a small part of it. The crate is `no_std` and doesn't allocate.

```rust
#[cfg(unix)]
let path = fspy_nostd::CStr::<fspy_nostd::Thin>::from(c"/tmp/example.shm");
#[cfg(windows)]
let path = fspy_nostd::wide_cstr!(r"C:\Temp\example.shm");

let memory = fspy_shm::create(path, 1024 * 1024)?.map()?;
unsafe { memory.as_ptr().write(17) };

// Usually in another process.
let same_memory = fspy_shm::open(path)?.map()?;
assert_eq!(unsafe { same_memory.as_ptr().read() }, 17);

// No more processes can open it. The two mappings keep working.
fspy_shm::remove(path)?;
```

Access to the bytes is not synchronized. Use atomics, or make sure in some other way that processes don't access the same bytes at the same time.

Nothing removes the file for you. If the process that should call `remove` is killed first, the file stays on disk.

## Requirements

Rust 1.100 or later on 64-bit Linux, macOS or Windows. On Windows, the file has to be on a volume that supports sparse files, and `remove` needs NTFS and Windows 10 1809 or later.

The crate also builds for targets whose `target_os` is `none`. It makes Linux system calls there, for code that runs in a Linux process without libc.

## Stability

This is a support crate for [fspy](https://github.com/voidzero-dev/vite-task/tree/main/crates/fspy), the file access tracker behind `vp run`. Its API may change between releases.
