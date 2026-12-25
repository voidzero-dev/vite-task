#[cfg(windows)]
use std::os::windows::io::{AsHandle as _, BorrowedHandle};

/// A child process that [`Command::spawn`](crate::Command::spawn)'s closure
/// can return.
///
/// It is implemented for [`std::process::Child`], and for tokio's with the
/// `tokio` feature. To spawn with another library, wrap its child in a type
/// of your own and implement this trait for it.
///
/// # Safety
///
/// On Windows, fspy writes into the memory of the process whose handle
/// `process_handle` returns. It must be the process `self` stands for,
/// spawned by the current process, and never the current process itself.
///
/// Other platforms have no requirements.
pub unsafe trait ChildProcess {
    /// The handle of the process, with the access rights `CreateProcess`
    /// gives it.
    #[cfg(windows)]
    fn process_handle(&self) -> BorrowedHandle<'_>;
}

// SAFETY: the handle is that of the child process std spawned.
unsafe impl ChildProcess for std::process::Child {
    #[cfg(windows)]
    fn process_handle(&self) -> BorrowedHandle<'_> {
        self.as_handle()
    }
}

// SAFETY: the handle is that of the child process tokio spawned.
#[cfg(feature = "tokio")]
unsafe impl ChildProcess for tokio::process::Child {
    #[cfg(windows)]
    fn process_handle(&self) -> BorrowedHandle<'_> {
        let handle =
            self.raw_handle().expect("a child that was not waited for has a process handle");
        // SAFETY: `self` keeps the handle open while it is borrowed: only
        // waiting for the child, which takes `&mut self`, closes it.
        unsafe { BorrowedHandle::borrow_raw(handle) }
    }
}
