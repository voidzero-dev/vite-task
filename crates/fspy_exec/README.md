# fspy_exec

Decides what an exec call does before the new program runs: which file runs, with which arguments, and which errno the call fails with. fspy resolves the execs it tracks on Linux and macOS with it.

**When an exec under fspy resolves or fails differently from the same exec untracked, fix it here.** Launch sites call `Exec::resolve` and must not add their own checks.

## Callers

- Linux: `fspy`'s spawn (`src/linux/mod.rs`), and the launcher's `SIGSYS` handler for the execs it traps (`fspy_preload_linux`, `src/exec.rs`).
- macOS: `fspy_shared_unix::spawn::handle_exec`, which both `fspy`'s spawn and the preload library go through.

`fspy::Command::spawn` searches `PATH` before it gets here, so `fspy`'s spawns turn the search off.

## Linux

`Exec::resolve` does what the kernel's `execve` and `execveat` do, up to the kernel's point of no return.

fspy never lets the kernel exec a tracked program. It execs the freestanding launcher ([`fspy_preload_linux`](../fspy_preload_linux/README.md)) instead, which loads the program itself. So the kernel never checks the program, and an error found after the launcher starts can't reach the caller: it ends the process. `Exec::resolve` must therefore return the errno the kernel's exec would return. It covers:

- Exec permission.
- `#!` handling as in `binfmt_script`. An interpreter may itself be a script, up to the depth where `exec_binprm` fails with `ELOOP`.
- The ELF checks that `binfmt_elf` makes before the point of no return and that real programs fail, such as a missing ELF interpreter.

It doesn't search `PATH`. libc or the shell does that before the `execve` that fspy traps, and moves on to the next entry based on the errno this crate returns.

## macOS

`Exec::resolve` does what libc's exec family and `posix_spawn` do, including the `PATH` search of the `p` variants. libc calls `execve` on each `PATH` candidate in turn. The search does the same: it resolves each candidate fully, and moves on after the errnos that Apple's libc moves on after.

XNU runs no interpreter that is itself a script, so that fails with `ENOEXEC`.

The real exec still runs afterwards and reports its own errors.

## How files are checked

Like the kernel, `Exec::resolve` checks every file an exec runs the same way: the program, then the interpreter of each `#!` script it meets. For each file it:

1. Checks exec permission by path, before opening the file, as exec does. A file it may not run, such as a device or a FIFO, is not opened.
2. Opens the file, once.
3. Checks exec permission again on the open file, since by then the path may lead elsewhere. Linux does this through `/proc/thread-self/fd`, so `/proc` must be mounted, as the launcher already requires. macOS uses `fgetattrlist`.
4. Reads the `#!` line and, on Linux, the ELF headers from that descriptor. It reads the headers with `fspy_elf_loader::Elf::read`, as the launcher does, so the two can't disagree on them.

It returns the program that runs, open. A launcher started by a tracked exec loads the program from that file, since the path could name another file by then. The launcher that `fspy` itself starts opens the program by path again.

It reports every path it reads through `on_path_read`, ending with the program that runs. It never reports the ELF interpreter, which the kernel reads inside the exec.

Loading the program belongs to [`fspy_elf_loader`](../fspy_elf_loader/README.md). Encoding the launch belongs to [`fspy_shared_unix`](../fspy_shared_unix/README.md).

## Limitations

- `binfmt_misc` handlers are not modelled. A file that only such a handler could run fails with `ENOEXEC`. Support would belong in this crate.
- On macOS, a file the kernel refuses with `ENOEXEC`, such as a script without `#!`, is not run with `/bin/sh` as `execvp` and `posix_spawnp` run it. This crate doesn't check Mach-O headers, so it only sees `ENOEXEC` for a malformed `#!` line or an interpreter that is a script.
- On Linux, only files the launcher can load succeed: native little-endian ELF64 `ET_EXEC` or `ET_DYN`, or a chain of `#!` scripts whose last interpreter is one. Others, such as 32-bit compat binaries, fail with `ENOEXEC`.
- A program or `#!` interpreter that is executable but not readable, such as `/usr/bin/sudo` (mode 4111) on macOS, fails with `EACCES`. The kernel, which needs only exec permission, runs it. This crate reads each file to look for a `#!` line, and on Linux the launcher reads the program to load it.
- On Linux, an ELF interpreter is only checked for being found and executable. If the launcher then can't load it, the process ends instead of the exec failing. That happens when the interpreter:
  - is not a regular file (the kernel fails with `EACCES`; a FIFO blocks the launcher),
  - is not an ELF file for this architecture (`ELIBBAD`), or
  - is not readable (the kernel runs it).

## Constraints

The crate is `#![no_std]`, keeps every string in the allocator the caller passes, and never uses the global allocator. So the macOS preload can resolve an exec in the child of `fork()` without touching libc's `malloc`, and the Linux launcher can resolve one in its `SIGSYS` handler.
