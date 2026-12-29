# fspy_artifact

Files that a binary needs on disk at runtime, for APIs that need a filesystem
path (`LoadLibrary`, `DYLD_INSERT_LIBRARIES`, helper binaries) rather than the
bytes you'd get from `include_bytes!`.

By default, `artifact!` embeds the files into the binary, and they're written to
the system temp dir when first needed. The on-disk filename is content-addressed
so repeated calls skip writing, multiple versions coexist, and stale files are
never mistaken for current ones.

## Shipping the files next to the binary

With the `sidecar` feature, the files ship next to the binary instead, which can
be an executable or a shared library such as a Node.js addon. Nothing is written
to disk at runtime. The crates that use `artifact!`, such as `fspy`, work the
same either way, so the crate that builds the binary turns the feature on:

1. Depend on `fspy_artifact` from the same source as `fspy`. Cargo then builds
   it once, with the feature, for every crate in the binary:

   ```toml
   fspy_artifact = { git = "https://github.com/voidzero-dev/vite-task", tag = "prebuilt-<commit>", features = ["sidecar"] }
   ```

   For a build in this workspace, select `fspy_artifact` too, as in
   `cargo build -p vt_bin -p fspy_artifact --features fspy_artifact/sidecar`.

2. Build the binary. Right after that, on the same machine, extract its files:

   ```bash
   cargo build -p fspy_artifact --bin fspy_extract_artifacts
   target/debug/fspy_extract_artifacts <binary> <output-dir>
   ```

   This copies the binary and the files to `<output-dir>`, which can be the
   folder the binary is in. Sign the copy after this, not before. On macOS, it
   gets an ad-hoc signature.

3. Ship everything in one folder, and keep the executable bits.

The binary has a slot for each file, with the path that the file had when the
binary was compiled. `fspy_extract_artifacts` copies the files from there and
clears the paths. A binary whose files weren't extracted reports an error when it
needs one. See the docs of `Artifact` and `extract` for details.
