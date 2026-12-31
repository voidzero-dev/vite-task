# fspy_preload_linux

The freestanding launcher that runs each program `vp run` tracks on Linux.

fspy spawns it in place of the program, with the program's own `argv` and,
in an environment variable, how to launch it (see `fspy_protocol::linux`).
A launcher that a tracked exec started also inherits the program's resolved
ELF file open, the one the exec was checked against, and loads the program
from it rather than from its path; the launcher fspy spawns first opens the
program's path. The launcher installs the
seccomp `SIGSYS` runtime from [`fspy_elf_loader`](../fspy_elf_loader/README.md),
loads the program in-process, and reports the paths of the file-system
syscalls it traps. A trapped `execve` re-enters the launcher, which keeps
tracking the new program; static executables are tracked like dynamic ones.

The launcher handles each trapped syscall in a signal handler, on the thread
that made it, which may itself be in a signal handler, in the child of
`fork()`, or in a `vfork` child that shares its parent's memory. So the
handler links no libc, takes no lock, and never waits for another thread,
which may be stopped or killed at any point. It allocates in
`fspy_os::pooled_bump`; the global allocator fails to link.

When seccomp is unavailable, the launcher reports the loss and execs the
program untracked.
