# fspy

Run a command and capture all the paths it tries to access.

## Linux implementation

`fspy` spawns the freestanding launcher in `fspy_preload_linux` in place of the program. The launcher loads the program in-process with `fspy_elf_loader` and traps its file system syscalls with a seccomp `SIGSYS` filter, recording them into the shared-memory channel (`fspy_protocol::channel`). Dynamic, static, glibc and musl programs are tracked the same way, and a traced `execve` runs the new program through the launcher again. The implementation is in `src/linux`.

When seccomp is unavailable, such as in a sandbox that blocks it, the program runs untracked and `fspy` reports `TrackingIncomplete::SeccompInstallFailed`.

A tracked process's `/proc/<pid>/exe` link names the launcher. The launcher points the process's name and its other `/proc/<pid>` records at the program, and tracked processes see the program in each other's `exe` links, but untracked processes see the launcher there.

## macOS implementation

It uses `DYLD_INSERT_LIBRARIES` to inject a shared library that intercepts file system calls. The implementation is in `src/macos`.

macOS doesn't load injected libraries into the programs it ships. In place of `sh`, `bash` and common tools such as `ls`, `cp`, `grep`, `sed`, `find`, `xargs`, `tar` and `sha256sum` in `/bin`, `/usr/bin` and `/sbin`, `fspy` runs its own builds, which it can track: [Oils](https://github.com/wan9chi/oils-for-unix-build) for the shells, and [darwin-utils](https://github.com/wan9chi/darwin-utils), built from Apple's sources, for the tools, which `DARWIN_UTILS_TOOLS` in `fspy_protocol` lists. Homebrew's builds of these tools are tracked.

Any other program that macOS doesn't load injected libraries into fails to start, so that no access goes unrecorded. `Command::spawn` returns `SpawnError::NotInjectable`. In a tracked process, the exec or `posix_spawn` fails with `EACCES`, the run goes on, and `Tracker::finish` returns its accesses as usual, with a `PathAccess::BlockedExec` record that names the program. These programs are:

- The others that come with macOS, such as `zsh`, `git` or `make`.
- Programs signed to refuse injected libraries: with the hardened runtime but without both the `com.apple.security.cs.allow-dyld-environment-variables` and the `com.apple.security.cs.disable-library-validation` entitlements, such as `go`, or with the `library` or `restrict` signing option.
- Programs for another architecture, such as x86-64 ones on Apple silicon, or arm64e ones.

`fspy_protocol` decides this from the program's file. It doesn't recognize set-user-ID programs, or the few Apple programs outside the system folders that macOS restricts for their private entitlements, such as Xcode's `createml`. Those still run untracked, with no error.

## Windows implementation

It uses [Detours](https://github.com/microsoft/Detours) to intercept file system calls. The implementation is in `src/windows`.

Only same-architecture processes can be injected with the preload DLL. When a tracked run launches a cross-architecture process (such as a 32-bit x86 binary on 64-bit Windows, or an emulated x64 binary from a native ARM64 process), `fspy` lets it run untracked and reports `TrackingIncomplete::UnsupportedProcessArchitecture` so the task result is not cached.

The loader reads the path of the preload DLL in the ANSI code page of each process, so a path that isn't ASCII, or is too long, gets an alias, `\\.\fspy-<pid>.dll`, which Windows removes when the process ends. If the alias can't be created, or the process is in an AppContainer, which may not be allowed to use it, the process runs untracked and `fspy` reports `TrackingIncomplete::PreloadAliasFailed`.

When the hooks can't be installed in a process, such as one that Windows forbids to generate code (Arbitrary Code Guard), the process runs untracked and `fspy` reports `TrackingIncomplete::HookInstallFailed`.

## Unified interface

`Command`, in `src/command.rs`, is configured like `std::process::Command`, except that it inherits no environment variables. `Command::spawn` returns a `tokio::process::Child` and a `Tracker`. Wait for the child, or kill it to cancel the run, then call `Tracker::finish` for the accesses the child and its descendants made until then:

```rust
let mut command = fspy::Command::new(program);
command.args(args);
let (mut child, tracker) = command.spawn()?;
let status = child.wait().await?;
for access in tracker.finish()?.iter() {
    // ...
}
```

`finish` returns `TrackingIncomplete` instead when a tracked process could not record something it went on to do.

## Preload Libraries

`DYLD_INSERT_LIBRARIES` and `Detours` require a shared library to be injected. The shared library of macOS is in the `fspy_preload_macos` crate, and the shared library of Windows is in the `fspy_preload_windows` crate. The Linux launcher is in the `fspy_preload_linux` crate.

By default, these files are embedded into the binary that uses `fspy`, and written to the system temp dir when first needed. With the `sidecar-artifacts` feature, they ship next to the binary instead, which takes a step after the build: see the [README of `fspy_artifact`](../fspy_artifact/README.md#shipping-the-files-next-to-the-binary).

## Stable Rust

Building `fspy` from source needs nightly Cargo (`-Z bindeps`). To depend on it with stable Rust, use a `prebuilt-<commit>` tag from [Releases](https://github.com/voidzero-dev/vite-task/releases):

```toml
fspy = { git = "https://github.com/voidzero-dev/vite-task", tag = "prebuilt-<commit>" }
```

`fspy`'s build script then downloads prebuilt files for the target from the tag's Release, which cover x86_64 and aarch64 on Linux, macOS, and Windows. To check that a file came from this repository's `Prebuilt tag` workflow, run:

```bash
gh attestation verify <file> --repo voidzero-dev/vite-task \
  --signer-workflow voidzero-dev/vite-task/.github/workflows/prebuilt.yml --source-ref refs/heads/main
```

Maintainers make a tag for a commit on `main` by running the `Prebuilt tag` workflow.
