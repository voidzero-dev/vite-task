# fspy_artifact

Embeds a file in the executable at compile time and writes it to disk when it is first needed.

Some APIs take a path, not bytes: `LoadLibrary`, `DYLD_INSERT_LIBRARIES`, starting a program. `include_bytes!` alone doesn't help there, and shipping the files separately would mean `vp` is no longer a single executable. `artifact!` embeds the file, and `Materialize::at_user_temp_dir` or `Materialize::at` writes it out and returns its path.

## Callers

- `fspy` embeds the preload library or launcher for the target, and on macOS the shell and coreutils that replace the system ones.
- `vt` embeds the `vt_client_napi` addon and the JSON Schemas of its JSON output.

## File names

A file is named `{name}_{hash}{suffix}`. The hash is the one a build script published at compile time in the variable `{env_var}_HASH`, if any. Otherwise it is the content's xxh3-128, computed when the file is written. Processes need no coordination, because the name says what is in the file:

- **It is written once.** If the file is there, its path is returned and nothing is read or written.
- **It is never stale.** A build with different content uses a different name.
- **Versions coexist.** Builds of different versions share the folder without overwriting each other. Nothing deletes old files.

## Rules

- **Only the current user may be able to write to the folder.** An existing file is trusted by name and its content is not checked. `at_user_temp_dir` ensures this: on Unix it uses `{temp}/{prefix}-{uid}` and fails if someone else could write there; on Windows the temp folder already belongs to the user. Callers of `at` must ensure it themselves.
- **A published hash must differ for different content** and be valid in a file name.
- **A file must appear under its final name complete.** It is written to a temporary file in the same folder, then renamed without replacing. If another process got there first, its file is used.
- **On Linux, this process must never hold an executable open for writing.** Another thread could fork meanwhile, and the child's copy of the descriptor makes running the file fail with `ETXTBSY`. A forked child writes executables instead (`src/linux.rs`).
- **Name the Linux launcher `fspy_preload`.** `fspy_elf_loader` recognizes launchers by a file name that starts with `fspy_preload_` (`LAUNCHER_PREFIX` in `src/sigsys/other_exe.rs`).
