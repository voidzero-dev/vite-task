# fspy

Run a command and capture all the paths it tries to access.

## Linux implementation

`fspy` spawns the freestanding launcher in `fspy_preload_linux` in place of the program. The launcher loads the program in-process with `fspy_elf_loader` and traps its file system syscalls with a seccomp `SIGSYS` filter, recording them into the shared-memory channel (`fspy_protocol::channel`). Dynamic, static, glibc and musl programs are tracked the same way, and a traced `execve` runs the new program through the launcher again. The implementation is in `src/linux`.

When seccomp is unavailable, such as in a sandbox that blocks it, the program runs untracked and `fspy` reports `TrackingIncomplete::SeccompInstallFailed`.

A tracked process's `/proc/<pid>/exe` link names the launcher. The launcher points the process's name and its other `/proc/<pid>` records at the program, and tracked processes see the program in each other's `exe` links, but untracked processes see the launcher there.

## macOS implementation

It uses `DYLD_INSERT_LIBRARIES` to inject a shared library that intercepts file system calls. The implementation is in `src/macos`.

macOS doesn't load injected libraries into the programs it ships. In place of `sh`, `bash` and the coreutils in `/bin` and `/usr/bin`, `fspy` runs its own builds, which it can track. Every other program that comes with macOS, such as `zsh`, `grep`, `sed`, `find` or `git`, runs untracked, and so does every program it starts. The same goes for programs from elsewhere that are signed to refuse injected libraries (hardened runtime without the `com.apple.security.cs.allow-dyld-environment-variables` entitlement). `fspy` does not report this yet: `Tracker::finish` succeeds without their accesses. Homebrew's builds of the tools above are tracked.

## Windows implementation

It uses [Detours](https://github.com/microsoft/Detours) to intercept file system calls. The implementation is in `src/windows`.

Only same-architecture processes can be injected with the preload DLL. When a tracked run launches a cross-architecture process (such as a 32-bit x86 binary on 64-bit Windows, or an emulated x64 binary from a native ARM64 process), `fspy` lets it run untracked and reports `TrackingIncomplete::UnsupportedProcessArchitecture` so the task result is not cached.

When the hooks can't be installed in a process, such as one that Windows forbids to generate code (Arbitrary Code Guard), the process runs untracked and `fspy` reports `TrackingIncomplete::HookInstallFailed`.

## Unified interface

`Command`, in `src/command.rs`, is configured like `std::process::Command`, except that it inherits no environment variables. `Command::spawn` hands a closure the `std::process::Command` that runs the program tracked. The closure spawns it, and `spawn` returns the child with a `Tracker`. Wait for the child, or kill it to cancel the run, then call `Tracker::finish` for the accesses the child and its descendants made until then:

```rust
let mut command = fspy::Command::new(program);
command.args(args);
let (mut child, tracker) = command.spawn(|mut cmd| cmd.spawn())?;
let status = child.wait()?;
for access in tracker.finish()?.iter() {
    // ...
}
```

`finish` returns `TrackingIncomplete` instead when a tracked process could not record something it went on to do.

The closure can use any process library whose command converts from std's, and configure what `Command` has no method for. With the `tokio` feature, it can return tokio's child:

```rust
let (mut child, tracker) = command
    .spawn(|cmd| tokio::process::Command::from(cmd).kill_on_drop(true).spawn())?;
```

For another library, wrap its child in a type of your own that implements `ChildProcess`, an unsafe trait that gives fspy the process handle it injects through on Windows.

## Preload Libraries

`DYLD_INSERT_LIBRARIES` and `Detours` require a shared library to be injected. The shared library of macOS is in the `fspy_preload_macos` crate, and the shared library of Windows is in the `fspy_preload_windows` crate. The Linux launcher is in the `fspy_preload_linux` crate.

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
