# fspy_test_dir

Temporary directories for the tests of the crates that `fspy_preload_macos` is built from.

Those tests can't use `tempfile`. Cargo unifies the features that a crate's dev-dependencies enable into the preload that `fspy` embeds, and `tempfile` enables the `std` feature of `bitflags`. The preload has its own `#[panic_handler]`, so it doesn't build when a dependency links `std`. This crate has no dependencies.
