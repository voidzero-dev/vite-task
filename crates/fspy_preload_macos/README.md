## fspy_preload_macos

The shared library injected by `DYLD_INSERT_LIBRARIES` on macOS to intercept file system calls.

This crate only contains the shared library's own code. `fspy_protocol::macos` adds the library to the programs that run tracked, both for `fspy` and for this library.

### Async-signal safety

Programs call the intercepted functions in signal handlers and in the child of `fork()`, where taking a lock that the interrupted code holds never returns. So the library doesn't link `std`, whose panics call `malloc`, take locks and use thread-local storage:

- A panic writes its message to stderr and calls `abort`. See `fspy_os::panic_handler!`.
- Using the global allocator fails to link, with `__fspy_global_allocator_must_not_be_used` as an undefined symbol. Allocate in `fspy_os::pooled_bump` instead.
- Not all of libc is safe to call: `getenv`, for one, takes the lock that `setenv` holds. Clippy disallows it; read the environment with `fspy_os::env::envs`.
- A dependency that links `std` fails to build, with ``found duplicate lang item `panic_impl` ``. Cargo unifies features, so a dev-dependency of one of the crates this library is built from can cause it too. That is why those crates' tests use `temp-dir`, which has no dependencies: `tempfile` enables the `std` feature of `bitflags`.

The `std` feature, on by default, links `std` after all. It is only for commands that select this crate itself, such as `cargo test`. To build the library that `fspy` injects, use `--no-default-features`.
