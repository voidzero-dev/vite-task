# output_globs___restore_error_goes_to_stderr

A cache error is printed to stderr, so callers that keep only stderr still see why the task failed. Here restoring a missing archive fails, which is printed the same way as a failed cache lookup.

## `vt run build`

first run — cache miss, writes the archive

```
$ vtt write-file dist/output.txt built
```

## `vtt rm --ext .tar.zst node_modules/.vite/task-cache`

delete the archive

```
```

## `vtt pipe-stdout -- vt run build`

the error is printed before `--- stdout ---`, so it went to stderr

**Exit code:** 1

```
✗ Cache restore failed. Run `vt cache clean` to clear the cache: failed to extract the output archive: <os error>
--- stdout ---
$ vtt write-file dist/output.txt built ◉ cache hit, replaying
```
