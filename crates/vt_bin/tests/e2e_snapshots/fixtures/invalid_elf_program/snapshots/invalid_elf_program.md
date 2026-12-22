# invalid_elf_program

The task runs an executable ELF file without program headers. The kernel's exec fails such a file with `ENOEXEC`, so the task fails to start.

## `node write-program.mjs`

```
```

## `vt run program`

**Exit code:** 101

```
$ ./program
panicked at crates/fspy_elf_loader/src/image.rs:105:9:
unsupported program-header count
```
