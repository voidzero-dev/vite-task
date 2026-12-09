//! Sentinel constants for probing whether the current process is already
//! traced by an outer fspy session.
//!
//! A caller probes by invoking `faccessat(PROBE_DIRFD, "", PROBE_MODE, PROBE_FLAGS)`.
//! Both the preload library's `faccessat` interposer and the Linux
//! `seccomp_unotify` supervisor's `faccessat`/`faccessat2` handlers recognize
//! the sentinel arguments and short-circuit with [`PROBE_REPLY`]. Without an
//! outer tracer, the kernel rejects the invalid descriptor/mode with `-1`.

use core::ffi::c_int;

/// Invalid file descriptor (`-1` is neither a valid fd nor `AT_FDCWD` on
/// Linux or macOS).
pub const PROBE_DIRFD: c_int = -1;

/// Mode value (`"FSPY"` in ASCII) with bits outside `R_OK | W_OK | X_OK`, so
/// the kernel unconditionally rejects it with `EINVAL`.
pub const PROBE_MODE: c_int = 0x4653_5059;

/// Flags passed to `faccessat` (`0` avoids userspace emulation in musl/glibc).
pub const PROBE_FLAGS: c_int = 0;

/// Positive return value synthesized by an active outer fspy tracer when it
/// observes the sentinel `faccessat` call. Real `faccessat` only returns `0`
/// or `-1`.
pub const PROBE_REPLY: c_int = 0x4653_5059;

/// Returns whether a `faccessat` / `faccessat2` call matches the nested-fspy
/// detection probe.
#[must_use]
pub const fn is_probe_call(dirfd: c_int, mode: c_int, flags: c_int) -> bool {
    dirfd == PROBE_DIRFD && mode == PROBE_MODE && flags == PROBE_FLAGS
}
