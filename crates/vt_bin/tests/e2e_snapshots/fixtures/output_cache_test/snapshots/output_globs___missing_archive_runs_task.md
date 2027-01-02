# output_globs___missing_archive_runs_task

When the archive of a cached result is missing, its output files can't be restored, so the result counts as not there: a dry run says the task would run, and a real run executes it and caches it again.

## `vt run build`

first run — cache miss, writes the archive

```
$ vtt write-file dist/output.txt built
```

## `vtt rm --ext .tar.zst node_modules/.vite/task-cache`

delete the archive

```
```

## `vt run --dry-run build`

dry run — doesn't promise a cache hit

```
$ vtt write-file dist/output.txt built
```

## `vt run build`

second run — cache miss, so the task executes

```
$ vtt write-file dist/output.txt built
```

## `vt run build`

third run — cache hit

```
$ vtt write-file dist/output.txt built ◉ cache hit, replaying

---
vt run: cache hit.
```
