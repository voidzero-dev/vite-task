# fspy_exec

Exec representation and resolution (`PATH` search and `#!` shebang parsing) shared by `fspy` and the Unix preload library.

The crate is `#![no_std]`, keeps every string in a caller-supplied allocator, and never uses the global allocator, so a preload can resolve an exec call in the child of `fork()` without touching libc `malloc`.
