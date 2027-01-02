# corrupt_archive

## `remote-cache-server start`

```
```

## `VP_REMOTE_CACHE=read-write VP_RUN_INTERNAL_HIDE_PENDING_UPLOADS=1 remote-cache-server run --github-actions vt run build`

```
$ vtt write-file dist/output.txt built

[remote-cache] POST /fetch 404
[remote-cache] PUT /blob/1 200
[remote-cache] POST /store 200
```

## `remote-cache-server corrupt-blob 1`

Overwrite the stored archive.

```
```

## `vt cache clean`

```
```

## `remote-cache-server run vt run build`

The downloaded archive doesn't have the hash that the entry names, so the task reruns.

```
$ vtt write-file dist/output.txt built ○ cache miss: downloaded archive is corrupt, executing

[remote-cache] POST /fetch 200 [1]
[remote-cache] GET /blob/1 200
```

## `vt run --last-details`

The details say so too.

```

━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━
    Vite+ Task Runner • Execution Summary
━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━

Statistics:   1 task • 0 cache hits • 1 cache miss
Performance:  0% cache hit rate

Task Details:
────────────────────────────────────────────────
  [1] remote-cache#build: $ vtt write-file dist/output.txt built ✓
      → Cache miss: downloaded archive is corrupt
━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━
```

## `vtt list-dir node_modules/.vite/task-cache --ext .tar.zst --recursive`

The corrupt download was removed, so only the archive of the rerun is left.

```
<uuid>.tar.zst
```

## `remote-cache-server stop`

```
```
