# codex_sandbox_in_task

The task runs a command in Codex CLI's sandbox. On Linux without a system `bwrap`, Codex opens the `bwrap` it bundles, checks its digest, and execs the open file through `/proc/self/fd/<n>`. The step compares the task with the same command run outside `vt run`, because some machines, such as CI's, forbid the `pivot_root` that `bwrap` then makes.

## `node compare.mjs`

```
different result inside `vt run`: exit code 101
panicked at crates/fspy_preload_linux/src/main.rs:230:14:
cannot open the program: Error(2)
```
