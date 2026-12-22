# missing_elf_interpreter

The task spawns Bun's musl build, as a `node_modules` installed on Alpine holds it. Its ELF interpreter, musl's dynamic loader, is missing on a glibc system, so the spawn fails with `ENOENT`, as it does untracked.

## `vt run spawn`

```
$ node spawn.mjs
spawn failed: ENOENT
```
