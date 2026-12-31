# script_without_shebang

The task's command is an executable script without a `#!` line. The kernel's exec fails it with `ENOEXEC`, and `vt run` then runs it with `sh`, as shells do, whether the task inherits stdio or writes to pipes, as it does with `--log=labeled` or when it is cached.

## `vt run uncached`

```
$ ./script one two ⊘ cache disabled
arguments: one two
```

## `vt run --log=labeled uncached`

```
[script-without-shebang#uncached] $ ./script one two ⊘ cache disabled
[script-without-shebang#uncached] arguments: one two
```

## `vt run cached`

```
$ ./script one two
arguments: one two
```

## `vt run cached`

cache hit

```
$ ./script one two ◉ cache hit, replaying
arguments: one two

---
vt run: cache hit.
```
