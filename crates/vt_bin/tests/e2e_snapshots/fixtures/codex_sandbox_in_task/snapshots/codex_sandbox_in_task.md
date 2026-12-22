# codex_sandbox_in_task

The task runs a command in Codex CLI's sandbox. On Linux without a system `bwrap`, Codex opens the `bwrap` it bundles, checks its digest, and execs the open file through `/proc/self/fd/<n>`.

## `vt run sandboxed`

**Exit code:** 101

```
$ codex sandbox -P :workspace vtt print sandboxed
panicked at crates/fspy_preload_linux/src/main.rs:230:14:
cannot open the program: Error(2)
```
