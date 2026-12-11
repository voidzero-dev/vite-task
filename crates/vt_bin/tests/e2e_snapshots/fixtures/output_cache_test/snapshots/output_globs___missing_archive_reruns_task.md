# output_globs___missing_archive_reruns_task

When the archive of a stored result is missing, its output files can't be restored. The lookup drops the result and the task executes again, which stores the result and its archive anew.

## `vt run build`

first run: cache miss, writes the archive

```
$ vtt write-file dist/output.txt built
```

## `vtt rm --ext .tar.zst node_modules/.vite/task-cache`

delete the archive

```
```

## `vt run build`

second run: the result's archive is gone, so the task executes

```
$ vtt write-file dist/output.txt built
```

## `vt run --last-details`

the task is reported as a cache miss

```

━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━
    Vite+ Task Runner • Execution Summary
━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━

Statistics:   1 task • 0 cache hits • 1 cache miss
Performance:  0% cache hit rate

Task Details:
────────────────────────────────────────────────
  [1] output-cache-test#build: $ vtt write-file dist/output.txt built ✓
      → Cache miss: no previous cache entry found
━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━
```

## `vtt rm -rf dist`

delete the outputs

```
```

## `vt run build`

third run: cache hit, restored from the archive the second run wrote

```
$ vtt write-file dist/output.txt built ◉ cache hit, replaying

---
vt run: cache hit.
```

## `vtt print-file dist/output.txt`

the outputs are back

```
built
```
