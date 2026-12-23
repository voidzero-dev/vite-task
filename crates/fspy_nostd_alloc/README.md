# fspy_nostd_alloc

Memory allocation for the fspy code that runs inside tracked processes.

That code can't use `malloc`, for two reasons:

- **It can be freestanding.** The Linux launcher runs without libc.
- **It must be async-signal-safe.** It can run in a signal handler or in the child of `fork()`, where calling `malloc` can deadlock the program.

This crate gets memory directly from the operating system instead. It provides bump allocators, and versions of [`fspy_nostd`](../fspy_nostd/README.md) operations that return allocated strings.
