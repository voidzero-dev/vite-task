## fspy_preload_macos

The shared library injected by `DYLD_INSERT_LIBRARIES` on macOS to intercept file system calls.

This crate only contains the shared library's own code. The injection is done in the `fspy` crate.
