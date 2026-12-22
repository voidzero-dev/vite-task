//! Writing an executable without a writable descriptor in this process.

use std::{
    ffi::CString,
    fs::{self, File},
    io::{self, Read as _},
    mem::MaybeUninit,
    os::{
        fd::{AsRawFd as _, FromRawFd as _, OwnedFd},
        unix::ffi::OsStrExt as _,
    },
    path::Path,
    ptr,
};

/// Creates `path`, which must not exist, with mode `0o755` (less the umask)
/// and fills it with `content` in a forked child, so this process never holds
/// the file open for writing. Runs `while_writing` in this process while the
/// child exists.
pub fn write_in_child(path: &Path, content: &[u8], while_writing: fn()) -> io::Result<()> {
    let c_path = CString::new(path.as_os_str().as_bytes())
        .map_err(|err| io::Error::new(io::ErrorKind::InvalidInput, err))?;

    // The child reports its result through a pipe rather than its exit
    // status, which holds only 8 bits and is lost when something else reaps
    // the child, such as `SIGCHLD` set to `SIG_IGN`. It's read without
    // blocking once the child has exited: a process that another thread forks
    // before this one closes the write end can hold it open indefinitely.
    let mut fds = [0; 2];
    // SAFETY: `fds` has room for both ends of the pipe.
    if unsafe { libc::pipe2(fds.as_mut_ptr(), libc::O_CLOEXEC | libc::O_NONBLOCK) } != 0 {
        return Err(io::Error::last_os_error());
    }
    // SAFETY: `pipe2` opened both descriptors, which nothing else owns.
    let (status_read, status_write) =
        unsafe { (OwnedFd::from_raw_fd(fds[0]), OwnedFd::from_raw_fd(fds[1])) };

    // The child inherits the signal mask: blocking signals keeps this
    // process's handlers from running in it. `SIGSYS` stays deliverable, since
    // the kernel kills a process whose seccomp trap raises a blocked one.
    let mut blocked = MaybeUninit::<libc::sigset_t>::uninit();
    let mut old = MaybeUninit::<libc::sigset_t>::uninit();
    // SAFETY: `sigfillset` initializes `blocked`, and `pthread_sigmask` reads
    // it and, when it succeeds, stores the previous mask in `old`.
    let masked = unsafe {
        libc::sigfillset(blocked.as_mut_ptr());
        libc::sigdelset(blocked.as_mut_ptr(), libc::SIGSYS);
        libc::pthread_sigmask(libc::SIG_SETMASK, blocked.as_ptr(), old.as_mut_ptr()) == 0
    };
    // SAFETY: the child only makes async-signal-safe calls on memory that
    // exists before the fork, then exits without returning.
    let pid = unsafe { libc::fork() };
    if pid == 0 {
        // SAFETY: `c_path` is NUL-terminated, `content` is valid for its
        // length, and `status_write` is open; `_exit` doesn't return.
        unsafe {
            let errno = write_file(&c_path, content);
            let bytes = errno.to_ne_bytes();
            while libc::write(status_write.as_raw_fd(), bytes.as_ptr().cast(), bytes.len()) < 0
                && *libc::__errno_location() == libc::EINTR
            {}
            libc::_exit(0)
        }
    }
    let fork_error = io::Error::last_os_error();
    if masked {
        // SAFETY: `old` holds the mask `pthread_sigmask` stored above.
        unsafe { libc::pthread_sigmask(libc::SIG_SETMASK, old.as_ptr(), ptr::null_mut()) };
    }
    drop(status_write);
    if pid < 0 {
        return Err(fork_error);
    }

    while_writing();

    // Wait for the child to exit. `ECHILD` means something else reaped it,
    // which also happens only once it exited.
    // SAFETY: `waitpid` accepts a null status pointer.
    while unsafe { libc::waitpid(pid, ptr::null_mut(), 0) } < 0 {
        let err = io::Error::last_os_error();
        match err.raw_os_error() {
            Some(libc::EINTR) => {}
            Some(libc::ECHILD) => break,
            _ => return Err(err),
        }
    }
    // The child wrote its result, which fits in the pipe in one write, after
    // it closed the file. Nothing to read means it died before reporting.
    let mut bytes = [0; size_of::<libc::c_int>()];
    let reported = File::from(status_read).read_exact(&mut bytes);
    match reported.map(|()| libc::c_int::from_ne_bytes(bytes)) {
        Ok(0) => Ok(()),
        Ok(errno) => Err(io::Error::from_raw_os_error(errno)),
        Err(_) => {
            let _ = fs::remove_file(path);
            Err(io::Error::other("the process writing the file died"))
        }
    }
}

/// Creates `path` and fills it with `content`, returning 0 on success or the
/// `errno` of the failure. Only makes async-signal-safe calls.
///
/// # Safety
///
/// `content` must be valid for reads of its length.
unsafe fn write_file(path: &CString, content: &[u8]) -> libc::c_int {
    let errno = || io::Error::last_os_error().raw_os_error().filter(|&errno| errno != 0);
    // SAFETY: `path` is NUL-terminated.
    let fd = unsafe {
        libc::open(
            path.as_ptr(),
            libc::O_WRONLY | libc::O_CREAT | libc::O_EXCL | libc::O_CLOEXEC,
            0o755,
        )
    };
    if fd < 0 {
        return errno().unwrap_or(libc::EIO);
    }
    let mut rest = content;
    let mut failure = None;
    while !rest.is_empty() {
        // SAFETY: `rest` is valid for reads of its length.
        let written = unsafe { libc::write(fd, rest.as_ptr().cast(), rest.len()) };
        if let Ok(written) = usize::try_from(written) {
            if written == 0 {
                failure = Some(libc::EIO);
                break;
            }
            rest = &rest[written..];
            continue;
        }
        let error = errno();
        if error != Some(libc::EINTR) {
            failure = Some(error.unwrap_or(libc::EIO));
            break;
        }
    }
    // SAFETY: `fd` is the descriptor opened above. Linux closes it even
    // when `close` fails with `EINTR`.
    if unsafe { libc::close(fd) } != 0 && failure.is_none() {
        let error = errno();
        if error != Some(libc::EINTR) {
            failure = Some(error.unwrap_or(libc::EIO));
        }
    }
    if let Some(failure) = failure {
        // SAFETY: `path` is NUL-terminated.
        unsafe { libc::unlink(path.as_ptr()) };
        return failure;
    }
    0
}
