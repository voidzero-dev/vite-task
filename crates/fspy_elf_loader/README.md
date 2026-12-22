# fspy_elf_loader

Exec in user space for fspy on Linux: loads an ELF program into the current process and jumps to it.

A kernel `execve` of the program would discard the signal handlers and mappings that fspy tracks it with. So fspy execs a freestanding launcher ([`fspy_preload_linux`](../fspy_preload_linux/README.md)), which installs the tracking and then loads the program with this crate. The launcher execs the program directly only when it can't track it.

## Callers

- `fspy_preload_linux` calls `sigsys::install`, then [`exec_elf`](src/lib.rs).
- [`fspy_exec`](../fspy_exec/README.md) calls [`Elf::read`](src/headers.rs) to check a program before the launcher is exec'd.
- [`fspy_elf_loader_tests`](../fspy_elf_loader_tests/README.md) tests the crate through `fspy_elf_loader_test_launcher`.

## Scope

This crate only maps and enters an ELF file. `PATH`, `#!`, policy, nested execs and reporting belong to its callers. It covers what real programs need, not all of `execve`.

`fspy_exec` decides whether an exec fails, and with which errno, before the launcher is exec'd. The kernel never sees the program, and a failure found here can only panic.

`Elf::read` reads the headers as the kernel's exec does before its point of no return, and fails where it does, mostly with `ENOEXEC`. `fspy_exec` checks the program with it and `exec_elf` loads with it, so the two can't disagree on the headers. A problem that `exec_elf` finds afterwards, such as overlapping segments, panics, as the kernel kills a process that fails after its point of no return.

## How a program is loaded

For a dynamic executable, the kernel maps the executable and its ELF interpreter (`PT_INTERP`, such as `ld-linux`), writes the startup data onto a new stack, and enters the interpreter. The interpreter loads the shared libraries, applies relocations and enters the executable's startup code, which eventually calls `main`.

A static executable has no `PT_INTERP`. The kernel maps only the executable and enters its `e_entry`. Static-PIE images are `ET_DYN` without an interpreter, and their startup code applies its own `RELATIVE` relocations.

`exec_elf` does the same mapping, stack and entry steps after the kernel has exec'd the launcher, and leaves the launcher's mappings and signal handlers in place:

|           | `PT_INTERP`                                       | no `PT_INTERP`                                      |
| --------- | ------------------------------------------------- | --------------------------------------------------- |
| `ET_DYN`  | dynamic PIE: enter ld.so, `AT_BASE` = interp bias | static-PIE or ld.so: enter `e_entry`, `AT_BASE` = 0 |
| `ET_EXEC` | dynamic non-PIE: same as dynamic PIE              | traditional static: enter `e_entry`, `AT_BASE` = 0  |

`AT_ENTRY` always names the executable's entry, even when the interpreter is entered first.

- **Mapping**: `PT_LOAD` segments are mapped as Linux's `elf_map` does, including shared pages, BSS and zeroed page ends.
- **Stack**: `argv` and `envp` strings are contiguous. The auxiliary vector is rebuilt: `AT_RANDOM` and the platform strings are copied, plain values and the vDSO are inherited.
- **`/proc` records**: one unprivileged `PR_SET_MM_MAP` call points `cmdline`, `environ`, `auxv`, the code and stack addresses in `stat`, and the `[stack]` label in `maps` at the program. This is best effort. Without `CONFIG_CHECKPOINT_RESTORE`, or under a filter that denies the call, they keep describing the launcher.
- **Entry**: a naked stub sets the stack pointer, clears the general-purpose registers and jumps. There is no return address.

## Requirements

- Native little-endian ELF64 on x86-64 or AArch64.
- `PT_GNU_STACK` must be non-executable.
- An `ET_EXEC` image must not overlap any existing mapping. The ELF interpreter must be `ET_DYN` and have no `PT_INTERP` of its own.
- `exec_elf` must run in a fresh, single-threaded process with no libc or TLS set up.
- Images must be trusted. This is not a sandbox.

The launcher is itself a static `ET_EXEC`. It sits at a high fixed address so that the low 4 GiB stays free for non-PIE programs:

| Arch    | Base                        |
| ------- | --------------------------- |
| x86-64  | `0x5500_0000_0000` (85 TiB) |
| AArch64 | `0x0002_0000_0000` (8 GiB)  |

These addresses are in regions that current LLVM ASan and TSan leave to the application on Linux. GCC 12's TSan on AArch64 still rejects the 8 GiB mapping. The addresses are a convention, not reserved ranges.

## Not a complete exec

Don't close these gaps in this crate unless a real program needs it:

- **`brk` and `start_brk`.** The kernel's break belongs to the launcher's mapping and can't be moved to the end of the program's image. glibc's `malloc` still works through `mmap`. Leave `brk` alone.
- **The `exe` link.** It still names the launcher to untracked processes, because changing it needs privilege. JavaScript tools and Chromium depend only on how a process sees itself, which the SIGSYS runtime handles, along with how other tracked processes see it.
- **The process name.** The caller sets it.
- GNU properties, executable stacks, ELF32 and other architectures.
- A growable stack. It is a fixed 8 MiB plus a guard page.
- Cleanup of descriptors, signals and personality.

## SIGSYS runtime

[`sigsys::install`](src/sigsys/mod.rs) traps the syscalls the caller chooses, with seccomp's `SECCOMP_RET_TRAP`. For each one, a `SIGSYS` handler runs a callback, then replays the syscall or returns a value. Syscalls from the launcher's executable segment pass, so the handler can issue them itself. The handler runs on private stacks with other signals blocked.

The runtime keeps itself working under the program:

- **`SIGSYS` handler.** `rt_sigaction(SIGSYS)` reads and writes a virtual disposition. Handlers of other signals are installed with `SIGSYS` left out of their masks.
- **Signal mask.** `rt_sigprocmask` is applied to the interrupted context's mask with `SIGSYS` left unblocked, since a trap with `SIGSYS` blocked kills the process.
- **Other `SIGSYS` signals.** One the runtime didn't raise, from the program's own seccomp filter or from `kill`, goes to the virtual disposition: the program's handler runs, or an unhandled trap kills the process. A syscall that both filters trap reaches the callback first.
- **Its own `exe` link**, such as `/proc/self/exe` or `/proc/<pid>/exe`, names the program. `readlink` returns the program's path, and trapped syscalls that follow the link get that path instead.
- **Another tracked process's `exe` link** names that process's program: the file mapped at its `startcode` in `/proc/<pid>/maps`, which `exec_elf` points at the program's code. It works for `readlink` and trapped syscalls in the same way. Launchers are recognized by a file name that starts with `fspy_preload_`, which comes from the artifact name in `fspy`.
- **`clone3` and `io_uring_setup`** fail with `ENOSYS`, so callers fall back to `clone`, which can't clear signal handlers, and to plain syscalls.
