# fspy_protocol

What `fspy`, which runs in the supervisor process, and `fspy_preload_*`, which run in the traced processes, have to agree on. `fspy` embeds the `fspy_preload_*` built with it, so both ends always come from the same version.

- `access`: the accesses a traced process reports.
- `channel`: the shared-memory channel it reports them through.
- `linux`, `macos` and `windows`: how each platform starts tracking a process, and what that process needs to know to track the ones it starts.
- `probe`: how `fspy` on Linux and macOS finds out that it is itself being traced.
