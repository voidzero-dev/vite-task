# output_globs___failed_restore_fails_cache_hit

When the output files of a cache hit can't be written, the run fails and suggests clearing the cache, instead of running the task over outputs that may be half restored.

## `vt run build`

first run — cache miss, writes the archive

```
$ vtt write-file dist/output.txt built
```

## `vtt rm -rf dist`

```
```

## `vtt write-file dist file`

put a file where the output directory goes

```
```

## `vt run build`

second run — cache hit, but restoring fails, so the run fails

**Exit code:** 1

```
$ vtt write-file dist/output.txt built ◉ cache hit, replaying
✗ Cache restore failed. Run `vt cache clean` to clear the cache: failed to extract the output archive: failed to unpack `<workspace>/dist/output.txt`: failed to unpack `dist/output.txt` into `<workspace>/dist/output.txt`: <os error>
```

## `vt run --last-details`

the task is reported as failed, with its error

**Exit code:** 1

```

━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━
    Vite+ Task Runner • Execution Summary
━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━

Statistics:   1 task • 0 cache hits • 0 cache misses • 1 failed
Performance:  0% cache hit rate

Task Details:
────────────────────────────────────────────────
  [1] output-cache-test#build: $ vtt write-file dist/output.txt built
      → Cache hit, but the outputs couldn't be restored
      ✗ Error: Cache restore failed. Run `vt cache clean` to clear the cache
        ↳ failed to extract the output archive
        ↳ failed to unpack `<workspace>/dist/output.txt`
        ↳ failed to unpack `dist/output.txt` into `<workspace>/dist/output.txt`
        ↳ <os error>
━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━
```
