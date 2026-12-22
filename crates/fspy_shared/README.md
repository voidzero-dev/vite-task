# fspy_shared

What fspy's supervisor and the code it runs inside tracked processes must agree on: the file-access records, the shared-memory channel that carries them, and the payload the Windows preload starts from.

## Modules

- `ipc`: the types that travel through the channel.
  - `PathAccess` is one file access. `Path` is the path in it.
  - `AccessMode` is the kind of access before its path is resolved. It is never sent.
  - `TrackingLoss` says why a process could not record something it went on to do.
- `ipc::channel`: a typed channel with many senders and one receiver, with `wincode` as the wire format. `ipc::access_channel` creates the one fspy uses. The shared-memory protocol under it has its own [README](src/ipc/channel/shm_io/README.md).
- `windows`: `Payload`, which the supervisor and the preload copy into each child process with Detours, and `unsupported_process_machine`, which finds children the preload DLL can't be injected into.

## Callers

| Crate                                        | Use                                                                                         |
| -------------------------------------------- | ------------------------------------------------------------------------------------------- |
| `fspy`                                       | Creates and closes the channel. Sends the reads made while resolving the program it starts. |
| `fspy_preload_linux`, `fspy_preload_windows` | Attach to the channel and send records.                                                     |
| `fspy_client_unix`, for `fspy_preload_macos` | The same on macOS.                                                                          |
| `fspy_shared_unix`                           | Puts the channel's configuration in what it hands to Linux and macOS processes.             |

## Rules

- **Send a record before performing the access it describes.** If a process can't track what it is about to do, it calls `report_loss` first. The channel can't detect a sender that acts first, so breaking this rule loses accesses silently.
- **Sending must work wherever the preloads run**: in signal handlers, in the child of `fork()`, under the Windows loader lock. `ChannelConf::sender`, `Sender::send` and `Sender::report_loss` must not use the global allocator, take locks or wait. `ChannelConf::sender` takes the allocator it needs.
- **The sending half builds for `target_os = "none"`**, where `fspy_preload_linux` runs without `std`. Gate anything that needs `std` with `cfg(not(target_os = "none"))`, as the receiver is. Keep the dev-dependencies scoped the same way, since Cargo unifies their features into the launcher's build.
- **The wire format has no version.** `fspy` embeds the preloads it runs, so both ends are built together and the format can change freely. `windows::PAYLOAD_ID` is the exception: `fspy` looks for it to detect that another fspy, possibly of another version, already tracks the current process. Don't change it.
- **`Path` and `PathAccess` are public API.** `fspy` re-exports them, so their docs appear in `fspy`'s documentation. Write those docs for `fspy`'s users.
- `Path` holds what the sender recorded, and nothing here normalizes it. Equal paths must be recorded in equal form, because callers dedupe by comparing them.
- A new `TrackingLoss` variant needs a matching variant in `fspy::TrackingIncomplete`.

`windows_arch` holds the architecture comparison without any Windows calls, so its tests run on every host.
