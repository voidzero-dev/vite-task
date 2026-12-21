# fspy_preload_linux

The freestanding launcher that runs each program `vp run` tracks on Linux.

fspy spawns it in place of the program, with the program's own `argv`, the
program's resolved ELF file open, and in an environment variable how to
launch it (see `fspy_shared_unix::linux`). The launcher loads the program
from that open file, the one fspy checked the exec against, and closes it
before the program starts. The launcher installs the
seccomp `SIGSYS` runtime from [`fspy_elf_loader`](../fspy_elf_loader/README.md),
loads the program in-process, and reports the paths of the file-system
syscalls it traps. A trapped `execve` re-enters the launcher, which keeps
tracking the new program; static executables are tracked like dynamic ones.

When seccomp is unavailable, the launcher reports the loss and execs the
program untracked.
