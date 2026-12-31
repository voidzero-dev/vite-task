# ctrl_c_ends_cached_shim_windows

On Windows, Ctrl+C makes `cmd.exe` ask "Terminate batch job (Y/N)?" while it runs a `.cmd` shim. A cached task's stdin is null, so the question is only printed and doesn't keep the run from ending.

## `vt run wait`

**→ expect-milestone:** `ready`

```
$ waiter
```

**← write-key:** `ctrl-c`

```
$ waiter
ctrl-c received
Terminate batch job (Y/N)?
```
