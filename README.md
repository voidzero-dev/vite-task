# Vite Task

Monorepo task runner with intelligent caching and dependency-aware scheduling, powering [`vp run`](https://github.com/voidzero-dev/vite-plus) in [Vite+](https://viteplus.dev).

## Getting Started

Install [Vite+](https://viteplus.dev), then run tasks from your workspace. See the [documentation](https://viteplus.dev/guide/run) for full usage.

```bash
vp run build              # run a task in the current package
vp run -r build           # run across all packages in dependency order
vp run -t @my/app#build   # run in a package and its transitive dependencies
vp run --cache build      # run with caching enabled
```

## Stable Rust

`fspy` and `vt` build their preloads and Node addon through Cargo artifact dependencies, which need nightly Cargo (`-Z bindeps`). To depend on this repository's crates with stable Rust, or without `-Z bindeps`, use a `stable-rust-<commit>` tag for all of them:

```toml
fspy = { git = "https://github.com/voidzero-dev/vite-task", tag = "stable-rust-<commit>" }
vt = { git = "https://github.com/voidzero-dev/vite-task", tag = "stable-rust-<commit>" }
```

The tag points at a commit on top of `<commit>`, on no branch, that removes those artifact dependencies. Instead, the build scripts download the target's files, built from `<commit>`, from the tag's GitHub Release with `curl`, and check them against the SHA-256s in `crates/fspy/prebuilt.txt` and `crates/vt/prebuilt.txt`. To read them from a folder, put the Release's files in it (`gh release download stable-rust-<commit>`) and set `VITE_TASK_PREBUILT_DIR` to its absolute path; on macOS, `fspy`'s build script still downloads the `oils-for-unix` and `coreutils` binaries that `fspy` embeds. The tag supports x86_64 and aarch64 on macOS, on Linux with glibc 2.17 or later or with musl, and on Windows with MSVC. Maintainers make a commit on `main` usable with stable Rust by running the `Stable Rust tag` workflow, which pushes the tag and publishes its Release.

The workflow attests the build provenance of each prebuilt file before pushing the tag. To check that a file in a tag's Release came from it, run:

```bash
gh attestation verify <file> --repo voidzero-dev/vite-task \
  --signer-workflow voidzero-dev/vite-task/.github/workflows/stable-rust.yml --source-ref refs/heads/main
```

## Sponsors

Thanks to [namespace.so](https://namespace.so) for powering our CI/CD pipelines with fast, free macOS and Linux runners.

## License

[MIT](LICENSE)

Copyright (c) 2026-present [VoidZero Inc.](https://voidzero.dev/)
