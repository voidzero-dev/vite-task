# invalid_elf_program

The task runs an executable ELF file without program headers. The kernel's exec fails such a file with `ENOEXEC`, so the task fails to start.

## `node write-program.mjs`

```
```

## `vt run program`

**Exit code:** 1

```
$ ./program
✗ Failed to spawn process: underlying os error: <os error>
```
