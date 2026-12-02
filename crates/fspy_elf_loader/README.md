# fspy_elf_loader

Linux userland exec for fspy, the file tracker behind `vp run`: map a target
ELF into the current process and jump to it, so intercept state installed
before entry (SIGSYS, handlers, mappings) survives.

The **Linux end state** is this path alone. Kernel `execve` of the target
would reset intercept state, so fspy must not exec the target. Resolve PATH
and shebang in userland, kernel-exec a freestanding launcher, then
[`exec_elf`](src/lib.rs). That replaces today's `LD_PRELOAD` vs
`seccomp_unotify` split (chosen from `PT_INTERP`). SIGSYS stays as the
intercept; it is not a second spawn backend.

This is a **compatibility contract**, not a complete `execve`. This crate
only maps and enters an ELF. PATH, shebang, policy, nested exec, and fspy
wiring belong above it. fspy already parses shebang in `fspy_shared_unix`;
the kernel will not, once it never sees the target.

## Support

Native little-endian ELF64 on x86-64 and AArch64. An executable `PT_GNU_STACK`
maps the stack executable, as Linux does. `ET_EXEC` that overlaps any retained
mapping is rejected.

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
- Naked enter stubs: install SP, clear dirty GPRs, jump (no return address).
- `SIGSYS` signal, `/proc/*/exe`, and custom `SyscallInterceptor` virtualization
  with a private pooled `SIGSYS` stack, virtualized `rt_sigaction` /
  `rt_sigprocmask` / `rt_sigpending` / masked waits / `fork` / `vfork`, and
  direct user memory copies that assume valid pointers.
- Wired into `fspy` via `fspy_preload_linux` as the sole Linux tracking backend.
- [`fspy_elf_loader_tests`](../fspy_elf_loader_tests/README.md): dynamic and
  static PIE/`ET_EXEC` runtimes, overlap rejection, malformed images, and
  `SIGSYS` + `/proc/*/exe` virtualization coverage.

## Not a complete exec

Do not try to close these in this crate unless a real target requires it:

- **`brk` / `start_brk`.** The kernel's brk belongs to the high launcher
  mapping. It cannot be moved to a Linux-faithful image end. glibc malloc
  still works via mmap; leave brk alone.
- **External `/proc` views.** `/proc/self/exe` and `/proc/<pid>/exe` are
  virtualized inside the tracked process, while external `/proc/<pid>/exe`
  observers still see the launcher binary. `/proc/self/auxv` still holds the
  kernel's vector for the launcher, so its `AT_PHDR`, `AT_PHNUM`, `AT_ENTRY`,
  and `AT_BASE` differ from what `getauxval` and the startup stack report, and
  inspecting program headers through it finds the launcher's.
- **Privileged / unsupported binaries.** `PR_SET_NO_NEW_PRIVS` is enabled for
  seccomp (so setuid/setgid and file-capability escalations do not apply), and
  ELF32 and `binfmt_misc` binaries are rejected with `ENOEXEC`.
- **Execute-only (`0111`) binaries.** Userland ELF mapping opens the executable
  with `O_RDONLY` to validate headers and `mmap` segments, so execute-only
  (`chmod 0111`) binaries cannot be mapped and fail with `EACCES`. The macOS
  tracker's exec preparation reads the executable too, to resolve `#!`, so
  they fail there as well.
- **Real-credential permission checks.** The executable's `X_OK` check uses
  `faccessat` with the real user and group IDs, so it does not match kernel
  exec permission when real and effective IDs differ, including IDs inherited
  from the parent.
- **No executable write protection.** The target is mapped from an ordinary
  read-only descriptor rather than kernel-execed, so Linux's `ETXTBSY` write
  exclusion does not apply. Opening a running target for writing succeeds, and
  truncating or overwriting it can crash the process with `SIGBUS` or corrupt
  its code. Executing a file that is still open for writing also succeeds.
- **Deleted or replaced `/proc/self/exe` targets.** Virtualized `/proc/self/exe`
  stores the target's path at load time rather than keeping an extra target fd
  open (which would break clean FD-table invariants):
  - When the target was a `memfd` or already unlinked at load time, `readlink`
    still reports the `" (deleted)"` path, while path-following `open`/`stat`/
    `execve` on `/proc/self/exe` reach the launcher instead.
  - When a target binary is replaced in place after load (e.g. via `rename`),
    path-following calls on `/proc/self/exe` follow the saved path to the new
    file rather than the original unlinked inode.
  - Only spellings of the link itself (`/proc/self/exe`, `/proc/<pid>/exe`,
    and their task forms) are virtualized. A symlink to it, or a path such as
    `/proc/self/root/proc/self/exe`, reaches the launcher, including when a
    program re-execs itself through one.
- **Launcher path visibility across mount changes.** Every tracked `execve`
  re-enters the materialized freestanding launcher binary on disk. If a tracked
  process tree changes its mount namespace or root (`chroot`, `pivot_root`, or
  a private `/tmp` mount hiding the materialized launcher path), subsequent
  child `execve` calls fail with `ENOENT`.
- **Signals during blocking trapped calls.** Trapped calls other than opens
  that may block and execs (`stat`, `getdents64`, `rename`, and so on, and
  `O_NONBLOCK`/`O_PATH` opens) are replayed with maskable signals blocked,
  which saves two `rt_sigprocmask` calls (about a quarter of a trapped call's
  cost). If one blocks, for example on FUSE or a soft NFS mount, `SIGINT`,
  `SIGTERM`, timers, and other handled signals wait until it returns,
  indefinitely if it never does. Masking can't defer `SIGKILL`, which
  `vp run` uses to cancel tasks.
- **Descriptor-relative scripts.** `execveat(dirfd, "script")` hands the
  script to its interpreter by absolute path rather than as
  `/dev/fd/<dirfd>/script`, so `$0` differs and the path no longer follows the
  directory if it is renamed.
- **Process-relative top-level programs.** The top-level program is resolved
  after the launcher is exec'd, so `/proc/self/exe` names the launcher (and
  fails with `EEXIST`), and a program named through an `FD_CLOEXEC` descriptor
  (`/proc/self/fd/<n>` or `/dev/fd/<n>`) fails with `ENOENT`. Execs inside
  tracked processes resolve such paths before exec'ing the launcher.
- **Copied argv after shebang expansion.** The target keeps the launcher's
  kernel argument strings, so writes to its `argv` (a process title, a
  scrubbed secret) show in `/proc/<pid>/cmdline`. When userland shebang
  expansion changes a top-level task's argv, the target gets copies instead,
  and `/proc/<pid>/cmdline` keeps the original arguments for its lifetime.
- **Shared descriptor tables.** In a child that shares its parent's descriptor
  table (`CLONE_FILES` without `CLONE_THREAD`, with or without `CLONE_VM`), the
  descriptors a tracked `execve` opens stay open in the processes still sharing
  the table after the exec, so repeated execs from such children can exhaust
  descriptors (`EMFILE`).
- **Free descriptor slots.** A tracked `execve` opens the target (and its
  interpreter) and duplicates a handoff descriptor before the kernel closes
  `FD_CLOEXEC` descriptors, so an exec from a full descriptor table fails with
  `EMFILE` where native exec, which needs no free slot, succeeds.
- **`kcmp`-denied environments.** Where `kcmp` is denied, a shared-VM child
  created with `CLONE_CHILD_CLEARTID` that execs does not have its
  `clear_child_tid` word cleared and woken, so a parent waiting on that futex
  can hang.
- **Signal stacks.** A trapped syscall delivers `SIGSYS` on the current stack
  before switching to a private one, so a handler that makes a trapped syscall
  on a `sigaltstack` needs room for one more kernel signal frame (about
  `AT_MINSIGSTKSZ`) plus trampoline headroom, or it overflows. The dispatcher
  always uses `SA_ONSTACK`, so a forwarded target `SIGSYS` handler (including
  `SIGSYS` from the target's own seccomp filter) runs on the alternate stack
  even when installed without `SA_ONSTACK`.
- **Thread cancellation.** Trapped syscalls are replayed from launcher code,
  outside glibc's PC-checked cancellation region, so `pthread_cancel` of a
  thread blocked in a trapped syscall (such as an `open` waiting on a FIFO or
  device) can hang instead of cancelling.
- **Virtualized `SIGSYS` state.** Only `rt_sigaction`, `rt_sigprocmask`,
  `rt_sigpending`, and masked waits see the target's virtual `SIGSYS` blocked
  and pending state:
  - The `sigwait` family and `signalfd` cannot consume a virtually pending
    `SIGSYS`.
  - Another handler's `sa_mask` (including `sigfillset`) does not defer
    `SIGSYS` while that handler runs.
  - Shared-VM children (`vfork`, raw `clone(CLONE_VM)`) do not inherit the
    virtual blocked bit, so `vfork` followed by `exec` starts with `SIGSYS`
    unblocked (glibc `pthread_create` threads re-apply their mask). A custom
    `SIGSYS` handler installed in a raw `CLONE_VM` child is replaced by the
    fatal default.
  - A virtually pending `SIGSYS` is lost across `exec`.
  - A successful raw `rt_sigpending` with a `sigsetsize` shorter than 8
    bytes omits a virtually pending `SIGSYS` (libc always passes 8).
  - A handler that blocks `SIGSYS` by editing its `ucontext`'s `uc_sigmask`
    (including with `sigfillset`) leaves the real `SIGSYS` blocked after it
    returns, so the next trapped syscall terminates the process.
  - An asynchronous, non-seccomp `SIGSYS` (from `kill`, `tgkill`, or a timer)
    interrupts otherwise untrapped blocking syscalls with `EINTR` when it is
    virtually blocked, when `SIGSYS` is ignored, and when the target's handler
    was installed with `SA_RESTART`. A process-directed one can stay pending
    indefinitely on a thread that virtually blocks it, even while another
    thread has it unblocked.
  - A masked wait (`ppoll`, `pselect6`, `epoll_pwait`) whose mask blocks
    `SIGSYS` retries after `EINTR` whenever a `SIGSYS` was deferred meanwhile,
    even if another signal's handler also interrupted it (for example one
    that raised `SIGSYS`), so it can swallow that `EINTR`: it returns at its
    timeout, or keeps waiting without one.
  - The virtual state lives in fixed tables: 2048 threads with virtual
    `SIGSYS` state at once, and 64 concurrently pending virtual `SIGSYS`
    signals. Past 2048 threads, an `rt_sigprocmask` change that needs a new
    slot fails with `ENOMEM`, and implicit updates (deferring `SIGSYS` around
    handlers and masked waits, marking it pending) are dropped, so deferral and
    delivery can go wrong. Past 64 pending signals, a further one is delivered
    with a synthetic `SI_TKILL` `siginfo` instead of its own, losing its
    sender, `si_code`, and value.
- GNU properties, other arches, growable stack (fixed 8–64 MiB from
  `RLIMIT_STACK` + guard), and personality cleanup.

Load failures panic and terminate. `exec_elf` is for a fresh single-threaded
process with no libc or TLS init. Trusted images only; this is not a sandbox.
