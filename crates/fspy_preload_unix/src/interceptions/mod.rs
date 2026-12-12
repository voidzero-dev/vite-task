mod access;
#[cfg(target_os = "macos")]
mod clone;
mod dirent;
#[cfg(target_os = "macos")]
mod dyld;
mod namespace;
mod open;
mod spawn;
mod stat;

#[cfg(target_os = "linux")]
mod linux_syscall;
