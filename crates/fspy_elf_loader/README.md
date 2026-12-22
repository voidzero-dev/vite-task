# fspy_elf_loader

Linux userland exec for fspy, the file tracker behind `vp run`: map a target
ELF into the current process and jump to it, so intercept state installed
before entry (SIGSYS, handlers, mappings) survives.

Kernel `execve` of the target would reset intercept state, so fspy never
execs the target. It resolves PATH and shebang in userland, kernel-execs a
freestanding launcher ([`fspy_preload_linux`](../fspy_preload_linux/README.md)),
which calls [`exec_elf`](src/lib.rs).

This is a **compatibility contract**, not a complete `execve`. This crate
only maps and enters an ELF. PATH, shebang, policy, nested exec, and fspy
wiring belong above it. Whether the exec fails, and with which errno, is
decided by [`fspy_exec`](../fspy_exec/README.md) before the launcher is
exec'd: the kernel never sees the target, and a failure found here can only
panic.
[`Elf::read`](src/headers.rs) reads the headers as the kernel's exec does
before its point of no return and fails where it does, mostly with
`ENOEXEC`. `fspy_exec`
checks the program with it and `exec_elf` loads with it, so a program that
passes the check loads. What `exec_elf` finds afterwards, such as overlapping
segments, panics, as the kernel kills a process that fails after its point
of no return.

## Support

Native little-endian ELF64 on x86-64 and AArch64. `PT_GNU_STACK` must be
non-executable. `ET_EXEC` that overlaps any retained mapping is rejected.

|           | `PT_INTERP`                                       | no `PT_INTERP`                                     |
| --------- | ------------------------------------------------- | -------------------------------------------------- |
| `ET_DYN`  | dynamic PIE: enter ld.so, `AT_BASE` = interp bias | static-PIE / ld.so: enter `e_entry`, `AT_BASE` = 0 |
| `ET_EXEC` | dynamic non-PIE: same as dynamic PIE              | traditional static: enter `e_entry`, `AT_BASE` = 0 |

All four cells load. With an interpreter, map both images and enter the
interpreter even though `AT_ENTRY` names the executable. Without one, map only
the executable.

The launcher is itself a static `ET_EXEC` at a high fixed address so the low
4 GiB stays free for non-PIE targets:

| Arch    | Base                        |
| ------- | --------------------------- |
| x86-64  | `0x5500_0000_0000` (85 TiB) |
| AArch64 | `0x0002_0000_0000` (8 GiB)  |

These sit in current LLVM Linux ASan/TSan application regions; GCC 12's AArch64
TSan still rejects the 8 GiB mapping. The addresses are conventions, not
reserved ranges.

## Done

- `PT_LOAD` mapping in the Linux `elf_map` shape (shared pages, BSS, padzero).
- Optional `PT_INTERP`, including padded interpreter paths.
- Startup stack: contiguous argv/envp strings, rebuilt auxv, copied
  `AT_RANDOM` / platform strings, inherited scalars and resident vDSO.
- `/proc` records: one unprivileged `PR_SET_MM_MAP` points `cmdline`,
  `environ`, `auxv`, the `stat` code and stack addresses, and the `[stack]`
  label in `maps` at the target. Best effort: without
  `CONFIG_CHECKPOINT_RESTORE`, or under a filter that denies the call, they
  keep describing the launcher.
- Naked enter stubs: install SP, clear dirty GPRs, jump (no return address).
- [`fspy_elf_loader_tests`](../fspy_elf_loader_tests/README.md): dynamic and
  static PIE/`ET_EXEC` runtimes, overlap rejection, malformed images. An
  ignored Node test exists (`--include-ignored` on Linux with Node on `PATH`).

## Not a complete exec

Do not try to close these in this crate unless a real target requires it:

- **`brk` / `start_brk`.** The kernel's brk belongs to the high launcher
  mapping. It cannot be moved to a Linux-faithful image end. glibc malloc
  still works via mmap; leave brk alone.
- **`/proc` identity.** The `exe` link still names the launcher to untracked
  processes, since changing it needs privilege. That is not a JS/Chromium
  identity gate. The process's own view is, and the SIGSYS runtime
  virtualizes it, along with other tracked processes' view. The process name
  is the caller's to set.
- GNU properties, executable stacks, ELF32, other arches, growable stack
  (fixed 8 MiB + guard), fd/signal/personality cleanup.

Load failures panic and terminate. `exec_elf` is for a fresh single-threaded
process with no libc or TLS init. Trusted images only; this is not a sandbox.

## SIGSYS runtime

[`sigsys::install`](src/sigsys/mod.rs) traps a caller-chosen syscall set with
seccomp `SECCOMP_RET_TRAP` and runs a callback for each in a `SIGSYS` handler,
which replays the syscall or returns a value. Syscalls from the launcher's
executable segment pass, so the handler can issue them. The handler runs on
private stacks with other signals blocked, and the runtime keeps itself
working under the target:

- `rt_sigaction(SIGSYS)` reads and writes a virtual disposition, and other
  signals' handlers are installed with `SIGSYS` left out of their masks.
- `rt_sigprocmask` is applied to the interrupted context's mask with `SIGSYS`
  left unblocked, since a trap with `SIGSYS` blocked kills the process.
- A `SIGSYS` the runtime didn't raise, from the target's own seccomp filter or
  from `kill`, goes to the virtual disposition: the target's handler runs, or
  an unhandled trap kills the process. A syscall both filters trap reaches the
  callback first.
- The process's own `exe` link, such as `/proc/self/exe` or
  `/proc/<pid>/exe`, names the target: `readlink` returns the target's path,
  and trapped syscalls that follow the link get the target's path instead.
- Another tracked process's `exe` link names that process's target, the file
  mapped at its `startcode` in `/proc/<pid>/maps`, which `exec_elf` points at
  the target's code. `readlink` returns its path, and trapped syscalls that
  follow the link get that path instead.
- `clone3` and `io_uring_setup` fail with `ENOSYS`, so callers fall back to
  `clone` (which cannot clear signal handlers) and plain syscalls.
