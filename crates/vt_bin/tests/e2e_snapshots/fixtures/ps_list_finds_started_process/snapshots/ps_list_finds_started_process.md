# ps_list_finds_started_process

The task starts a process and looks it up with `ps-list`, which names each process after its executable. On Linux, that's the target of `/proc/<pid>/exe`.

## `vt run find`

```
$ node find.mjs
found the started process by name
```
