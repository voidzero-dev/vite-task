## fspy_preload_macos

The shared library injected by `DYLD_INSERT_LIBRARIES` on macOS to intercept file system calls.

This crate only contains the shared library's own code. `fspy_protocol::macos` adds the library to the programs that run tracked, both for `fspy` and for this library.
