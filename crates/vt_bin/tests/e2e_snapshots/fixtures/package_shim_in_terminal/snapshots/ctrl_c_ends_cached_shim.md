# ctrl_c_ends_cached_shim

Ctrl+C ends a cached task that runs a package shim.

## `vt run wait`

**→ expect-milestone:** `ready`

```
$ waiter
```

**← write-key:** `ctrl-c`

```
$ waiter
ctrl-c received
```
