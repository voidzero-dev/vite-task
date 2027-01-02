//! Finding the file of the executable or shared library that code is in.

#[cfg(windows)]
pub use windows::module_path;

#[cfg(target_os = "linux")]
pub use self::linux::module_path;
#[cfg(all(unix, not(target_os = "linux")))]
pub use self::unix::module_path;

#[cfg(target_os = "linux")]
mod linux {
    use std::{
        ffi::{OsStr, c_void},
        fs, io,
        os::unix::ffi::OsStrExt as _,
        path::PathBuf,
    };

    /// The path of the executable or shared library that has `address` in its
    /// constant data.
    ///
    /// Reads the kernel's list of mappings instead of calling `dladdr`, which
    /// always fails in a static musl executable, and names the executable by
    /// its `argv[0]` in glibc. The kernel's path is absolute, with symlinks
    /// resolved.
    pub fn module_path(address: *const c_void) -> io::Result<PathBuf> {
        let maps = fs::read("/proc/self/maps")?;
        find_mapped_file(&maps, address.addr())
            .ok_or_else(|| io::Error::other("this code isn't in a file in /proc/self/maps"))
    }

    /// The file mapped at `address`, from the content of `/proc/<pid>/maps`.
    fn find_mapped_file(maps: &[u8], address: usize) -> Option<PathBuf> {
        maps.split(|&byte| byte == b'\n').find_map(|line| {
            // `start-end perms offset dev inode     path`
            let range = line.split(|&byte| byte == b' ').next()?;
            let (start, end) = str::from_utf8(range).ok()?.split_once('-')?;
            let range =
                usize::from_str_radix(start, 16).ok()?..usize::from_str_radix(end, 16).ok()?;
            if !range.contains(&address) {
                return None;
            }
            // No field before the path has a slash.
            let path = &line[line.iter().position(|&byte| byte == b'/')?..];
            Some(PathBuf::from(OsStr::from_bytes(&unescape_newlines(path))))
        })
    }

    /// The kernel writes a newline in a path as `\012`, and nothing else
    /// escaped.
    fn unescape_newlines(path: &[u8]) -> Vec<u8> {
        let mut unescaped = Vec::with_capacity(path.len());
        let mut rest = path;
        while let Some((&byte, tail)) = rest.split_first() {
            if let Some(tail) = rest.strip_prefix(br"\012") {
                unescaped.push(b'\n');
                rest = tail;
            } else {
                unescaped.push(byte);
                rest = tail;
            }
        }
        unescaped
    }

    #[cfg(test)]
    mod tests {
        use super::*;

        #[test]
        fn finds_the_file_mapped_at_an_address() {
            let maps = b"\
55d0c000-55d0e000 r--p 00000000 fd:01 1311 /usr/bin/a b
55d0e000-55d10000 r-xp 00002000 fd:01 1311 /opt/x\\012y
7f000000-7f001000 rw-p 00000000 00:00 0
7ffd0000-7ffd2000 rw-p 00000000 00:00 0    [stack]
";
            let find = |address| find_mapped_file(maps, address);
            assert_eq!(find(0x55d0_c000), Some(PathBuf::from("/usr/bin/a b")));
            assert_eq!(find(0x55d0_dfff), Some(PathBuf::from("/usr/bin/a b")));
            assert_eq!(find(0x55d0_e000), Some(PathBuf::from("/opt/x\ny")));
            assert_eq!(find(0x7f00_0000), None);
            assert_eq!(find(0x7ffd_0000), None);
            assert_eq!(find(0x1000), None);
        }
    }
}

#[cfg(all(unix, not(target_os = "linux")))]
mod unix {
    use std::{
        ffi::{CStr, OsStr, c_void},
        fs, io,
        mem::MaybeUninit,
        os::unix::ffi::OsStrExt as _,
        path::PathBuf,
    };

    /// The path of the executable or shared library that has `address` in its
    /// constant data, with symlinks resolved.
    ///
    /// macOS makes the path that `dladdr` returns absolute when it loads the
    /// file, so changing the current folder later doesn't matter.
    pub fn module_path(address: *const c_void) -> io::Result<PathBuf> {
        let mut info = MaybeUninit::<libc::Dl_info>::uninit();
        // SAFETY: `dladdr` accepts any address, and `info` is writable.
        if unsafe { libc::dladdr(address, info.as_mut_ptr()) } == 0 {
            return Err(io::Error::other("this code isn't in a loaded file"));
        }
        // SAFETY: `dladdr` succeeded, so it filled `info`, whose `dli_fname`
        // is a C string that lives as long as the file stays loaded. This code
        // is in that file.
        let path = unsafe { CStr::from_ptr(info.assume_init().dli_fname) };
        fs::canonicalize(OsStr::from_bytes(path.to_bytes()))
    }
}

#[cfg(windows)]
mod windows {
    use std::{
        ffi::{OsString, c_void},
        fs, io,
        os::windows::ffi::OsStringExt as _,
        path::PathBuf,
        ptr,
    };

    use winapi::um::libloaderapi::{
        GET_MODULE_HANDLE_EX_FLAG_FROM_ADDRESS, GET_MODULE_HANDLE_EX_FLAG_UNCHANGED_REFCOUNT,
        GetModuleFileNameW, GetModuleHandleExW,
    };

    /// The path of the executable or DLL that has `address` in its constant
    /// data.
    ///
    /// Windows returns the path that the file was loaded by. If that's a
    /// symlink, this is the path of the file it links to. Node.js loads addons
    /// by a `\\?\` path, which not every API takes, so this isn't one unless it
    /// has to be.
    pub fn module_path(address: *const c_void) -> io::Result<PathBuf> {
        let mut module = ptr::null_mut();
        // SAFETY: with `FROM_ADDRESS`, the second argument is any address in
        // the module, and `module` is writable.
        let found = unsafe {
            GetModuleHandleExW(
                GET_MODULE_HANDLE_EX_FLAG_FROM_ADDRESS
                    | GET_MODULE_HANDLE_EX_FLAG_UNCHANGED_REFCOUNT,
                address.cast(),
                &raw mut module,
            )
        };
        if found == 0 {
            return Err(io::Error::last_os_error());
        }

        // `GetModuleFileNameW` cuts a path that doesn't fit, and then returns
        // the buffer's size. Paths can be longer than `MAX_PATH`.
        let mut path = vec![0_u16; 512];
        loop {
            let capacity = u32::try_from(path.len()).map_err(io::Error::other)?;
            // SAFETY: this code is in `module`, so it stays loaded, and `path`
            // has room for `capacity` units.
            let len = unsafe { GetModuleFileNameW(module, path.as_mut_ptr(), capacity) };
            if len == 0 {
                return Err(io::Error::last_os_error());
            }
            if len < capacity {
                path.truncate(len as usize);
                let path = PathBuf::from(OsString::from_wide(&path));
                // Other paths aren't resolved: that fails on some volumes.
                return if fs::symlink_metadata(&path).is_ok_and(|metadata| metadata.is_symlink()) {
                    dunce::canonicalize(&path)
                } else {
                    Ok(dunce::simplified(&path).to_path_buf())
                };
            }
            path.resize(path.len() * 2, 0);
        }
    }
}
