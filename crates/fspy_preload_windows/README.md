## fspy_preload_windows

The shared library injected by `Detours` on Windows.

This crate only contains the shared library's own code. The `fspy` crate injects it.

### No `std`

The library runs in `DllMain` and wherever a program calls an intercepted function, which can be under the loader lock, where `std` isn't fully supported. So the library doesn't link `std`:

- A panic writes its message to stderr and ends the process with status `0xC0000602`. See `fspy_os::panic_handler!`.
- Using the global allocator fails to link, with `__fspy_global_allocator_must_not_be_used` as an undefined symbol. Allocate in `fspy_os::pooled_bump` instead. Only release builds check this, and they need LTO to link: Windows linkers also report undefined symbols that only unused code needs, which LTO removes first. With debug assertions, using the global allocator panics instead.
- A dependency that links `std` fails to build, with ``found duplicate lang item `panic_impl` ``. Cargo unifies features, so a dev-dependency of one of the crates this library is built from can cause it too. The README of `fspy_preload_macos` has an example.

The `std` feature, on by default, links `std` after all. It is only for commands that select this crate itself, such as `cargo test`. To build the library that `fspy` injects, use `--no-default-features`.
