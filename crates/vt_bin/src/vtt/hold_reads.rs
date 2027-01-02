/// hold-reads `<file>` `<dir>`
///
/// Holds other processes' reads of `<file>` until another process releases
/// them, for testing that a blocked read doesn't stop other work:
///
/// 1. Make reading `<file>` wait, then join the barrier `<dir>` `held` 2, so
///    that its other participant knows a read of `<file>` would wait.
/// 2. Join the barrier `<dir>` `released` 2, then replace the file's content
///    with `changed`, let the waiting read finish and exit.
///
/// On Unix, `<file>` is made so long that reading it doesn't end in time. It's
/// sparse, so it takes up no space. What the waiting read gets depends on when
/// the file is cut short again, but it's never the content from before. On
/// Windows, an exclusive oplock is taken on `<file>`. Another process's open
/// breaks it and waits until the oplock's handle is closed. The file is
/// released only once there's such an open.
pub fn run(args: &[String]) -> Result<(), Box<dyn std::error::Error>> {
    let [file, dir] = args else {
        return Err("Usage: vtt hold-reads <file> <dir>".into());
    };
    hold(std::path::Path::new(file), std::path::Path::new(dir))
}

/// What `<file>` is left with.
const CHANGED: &[u8] = b"changed\n";

#[cfg(unix)]
fn hold(file: &std::path::Path, dir: &std::path::Path) -> Result<(), Box<dyn std::error::Error>> {
    use std::os::unix::fs::FileExt as _;

    /// 8 TiB, half of what ext4 allows. Reading it takes many minutes.
    const ENDLESS: u64 = 8 << 40;

    let held = std::fs::OpenOptions::new().write(true).open(file)?;
    held.set_len(ENDLESS)?;
    crate::barrier::wait(dir, "held", 2)?;

    crate::barrier::wait(dir, "released", 2)?;
    held.write_all_at(CHANGED, 0)?;
    held.set_len(CHANGED.len() as u64)?;
    Ok(())
}

#[cfg(windows)]
fn hold(file: &std::path::Path, dir: &std::path::Path) -> Result<(), Box<dyn std::error::Error>> {
    use std::os::windows::{
        fs::{FileExt as _, OpenOptionsExt as _},
        io::AsRawHandle as _,
    };

    use windows_sys::Win32::{
        Foundation::ERROR_IO_PENDING,
        Storage::FileSystem::FILE_FLAG_OVERLAPPED,
        System::{
            IO::{DeviceIoControl, GetOverlappedResult, OVERLAPPED},
            Ioctl::FSCTL_REQUEST_OPLOCK_LEVEL_1,
        },
    };

    // The oplock request stays pending while the oplock is held, and is
    // completed when it breaks. Leaked so that it outlives the request on
    // every path.
    // SAFETY: `OVERLAPPED` is a plain C struct, valid when zeroed.
    let overlapped: *mut OVERLAPPED = Box::into_raw(Box::new(unsafe { std::mem::zeroed() }));
    // The default share mode lets the other process open the file, which
    // breaks the oplock.
    let held = std::fs::OpenOptions::new()
        .read(true)
        .write(true)
        .custom_flags(FILE_FLAG_OVERLAPPED)
        .open(file)?;
    let handle = held.as_raw_handle();
    // SAFETY: `handle` is an open file handle for overlapped I/O, and
    // `overlapped` lives until the process exits. A level 1 oplock request
    // takes no buffers.
    let requested = unsafe {
        DeviceIoControl(
            handle,
            FSCTL_REQUEST_OPLOCK_LEVEL_1,
            std::ptr::null(),
            0,
            std::ptr::null_mut(),
            0,
            std::ptr::null_mut(),
            overlapped,
        )
    };
    let error = std::io::Error::last_os_error();
    if requested != 0 {
        return Err("the oplock request completed without holding the oplock".into());
    }
    if error.raw_os_error() != i32::try_from(ERROR_IO_PENDING).ok() {
        return Err(std::format!("failed to take an oplock: {error}").into());
    }
    crate::barrier::wait(dir, "held", 2)?;

    let mut transferred = 0;
    // SAFETY: `overlapped` is the pending request on `handle`. With no event
    // in it, the wait is on `handle`, which has no other I/O.
    if unsafe { GetOverlappedResult(handle, overlapped, &raw mut transferred, 1) } == 0 {
        return Err(std::io::Error::last_os_error().into());
    }
    crate::barrier::wait(dir, "released", 2)?;
    // The file was shorter, so nothing of it is left.
    if held.seek_write(CHANGED, 0)? != CHANGED.len() {
        return Err("the file was only partly written".into());
    }
    // Closing the handle acknowledges the break, and the waiting open
    // proceeds.
    drop(held);
    Ok(())
}
