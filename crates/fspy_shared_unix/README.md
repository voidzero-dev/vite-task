# fspy_shared_unix

How fspy starts tracking a process on Linux and macOS: what it hands to the code it runs inside the process, and how it changes an exec so that the new program is tracked too. [`fspy_shared`](../fspy_shared/README.md) has the parts that Windows shares.

## Modules

- `linux`: `Launch`, which tells the launcher ([`fspy_preload_linux`](../fspy_preload_linux/README.md)) which program to run and which channel to report to. It travels in the `FSPY_LAUNCH` environment variable. The launcher removes the variable before the program starts.
- `payload` (macOS): `Payload`, which tells the preload library which channel to report to and where the files fspy injects are. It travels in `FSPY_PAYLOAD`, which tracked processes keep and pass on.
- `spawn` (macOS): `handle_exec` resolves an exec with [`fspy_exec`](../fspy_exec/README.md), then edits it so that the new process loads the preload library.
- `probe`: the `faccessat` call that `fspy` makes to find out whether another fspy already tracks the current process.
- `codec` (private): the wire form of `Launch` and `Payload`, `wincode` in unpadded base64.

`is_dynamically_linked_to_libc` (Linux) is only for `fspy`'s tests.

## Callers

| Crate                                        | Use                                                                                     |
| -------------------------------------------- | --------------------------------------------------------------------------------------- |
| `fspy`                                       | Encodes the first `Launch` or `Payload`, calls `handle_exec` on macOS, makes the probe. |
| `fspy_preload_linux`                         | Decodes its `Launch`, encodes one for each exec it traps, answers the probe.            |
| `fspy_client_unix`, for `fspy_preload_macos` | Decodes the `Payload`, calls `handle_exec` for each exec and `posix_spawn`.             |
| `fspy_preload_macos`                         | Answers the probe.                                                                      |

## What `handle_exec` changes on macOS

macOS doesn't load injected libraries into its own protected programs, so `handle_exec` treats `/bin` and `/usr/bin` specially:

- `sh` and `bash` run the shell that fspy ships instead.
- The tools in `COREUTILS_FUNCTIONS` run the coreutils that fspy ships instead.
- Anything else there runs without `DYLD_INSERT_LIBRARIES` and `FSPY_PAYLOAD`, so neither it nor what it starts is tracked.

For every other program, and for the replacements, it adds the preload library to `DYLD_INSERT_LIBRARIES` and sets `FSPY_PAYLOAD`. The library goes last in the list, after any the user put there. If a user's library answers a call without forwarding it, fspy doesn't record that call, which matches what the system did.

## Rules

- **Errnos, `PATH` search, `#!` and other exec behavior belong in `fspy_exec`.** `handle_exec` only makes relative paths absolute and injects.
- **Allocate only in the allocator the caller passes.** `handle_exec` can run in the child of `fork()`, where `malloc` can deadlock, and `Launch` is decoded and encoded where there is no `malloc`. Encoding and decoding leak into that allocator, so callers pass a bump.
- **`linux`, `probe` and `codec` build for `target_os = "none"`**, with `core` and `alloc` only.
- **Don't change the probe's values.** The two fspys can be of different versions. If the outer one didn't recognize the probe, the inner one would track processes that are already tracked. `Launch` and `Payload` can change freely, since `fspy` embeds the code that reads them.
- `COREUTILS_FUNCTIONS` must list exactly what the shipped coreutils supports. A test in `fspy` (`src/macos/macos_artifacts.rs`) compares the two.
