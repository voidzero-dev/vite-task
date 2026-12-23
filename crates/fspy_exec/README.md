# fspy_exec

Decides what an exec call does before the new program runs: which file runs, with which arguments, and which errno the call fails with. `fspy` and the Unix preloads share it to resolve the execs they track.

## Scope

- **Linux: what the kernel's `execve` / `execveat` would do**, up to the kernel's point of no return. fspy never lets the kernel exec a tracked program. It execs the freestanding launcher ([`fspy_preload_linux`](../fspy_preload_linux/README.md)) instead, which loads the program itself. So the kernel never runs these checks on the program, and an error found after the launcher starts can no longer reach the caller: it ends the process instead. `Exec::resolve` must therefore return the errno the kernel's exec would return. That covers exec permission, `#!` handling as in `binfmt_script` (including interpreters that are themselves scripts, up to the depth `exec_binprm` allows before failing with `ELOOP`), and the ELF checks `binfmt_elf` makes before the point of no return that real programs fail, such as a missing ELF interpreter. `PATH` is not searched on Linux: libc or the shell searches it before the `execve` that fspy traps, and moves on to the next entry based on the errno this crate returns.
- **macOS: what libc's exec family and `posix_spawn` would do**, including the `PATH` search of the `p` variants. Like libc, which calls `execve` on each `PATH` candidate in turn, the search resolves each candidate fully and moves on to the next entry after the errnos Apple's libc moves on after. XNU runs no interpreter that is itself a script, so that fails with `ENOEXEC`. The real exec still runs afterwards and reports its own errors.

Like the kernel's exec, `Exec::resolve` checks every file an exec runs the same way: the program, then the interpreter of each `#!` script it meets. It checks exec permission by path before opening, as exec does, so it never opens a file it may not run (a device, a FIFO). It then opens each file once and checks exec permission again on the open file, since by then the path may lead elsewhere (on Linux through `/proc/thread-self/fd`, so `/proc` must be mounted, as the launcher already requires; on macOS with `fgetattrlist`), and reads both its `#!` line and, on Linux, its ELF headers from that descriptor. The ELF headers are read with `fspy_elf_loader::Elf::read`, the same function the launcher reads them with, so a program that passes the check is one the launcher loads.

When an exec under fspy resolves or fails differently from the same exec untracked, fix it here. Launch sites (`fspy`'s spawn, the Linux launcher's `SIGSYS` exec handler, the macOS preload) call `Exec::resolve` and must not add their own checks.

`Exec::resolve` returns the program that runs, open: on Linux a launcher started by a tracked exec loads the program from that file rather than opening its path again, which could name another file by then. `Exec::resolve` reports every path it reads through `on_path_read`, as an absolute path in the directory the exec runs in, ending with the program that runs. It never reports the ELF interpreter, which the kernel reads inside the exec. Loading the program belongs to [`fspy_elf_loader`](../fspy_elf_loader/README.md), and encoding the launch belongs to `fspy_shared_unix`.

## Limitations

- `binfmt_misc` handlers are not modelled. A file only such a handler could run fails with `ENOEXEC`. Support would belong in this crate.
- On macOS, a file the kernel refuses with `ENOEXEC`, such as a script without `#!`, is not run with `/bin/sh` as `execvp` and `posix_spawnp` run it. This crate doesn't check Mach-O headers, so it only sees `ENOEXEC` for a malformed `#!` line.
- On Linux, only files the launcher can load succeed: native little-endian ELF64 `ET_EXEC` or `ET_DYN`, or a chain of `#!` scripts whose last interpreter is one. Others, such as 32-bit compat binaries, fail with `ENOEXEC`.
- A program or `#!` interpreter that is executable but not readable, such as `/usr/bin/sudo` (mode 4111) on macOS, fails with `EACCES`, where the kernel, which needs only exec permission, runs it. This crate reads each file to look for a `#!` line, and on Linux the launcher reads the program to load it.
- On Linux, an ELF interpreter is only checked for being found and executable. If the launcher then cannot load it, the process ends instead of the exec failing. That happens when the interpreter is not a regular file (the kernel fails with `EACCES`; a FIFO blocks the launcher), is not an ELF file for this architecture (`ELIBBAD`), or is not readable (the kernel runs it).

## Constraints

The crate is `#![no_std]`, keeps every string in a caller-supplied allocator, and never uses the global allocator. So a preload can resolve an exec call in the child of `fork()` without touching libc `malloc`, and the Linux launcher can resolve one in its `SIGSYS` handler.
