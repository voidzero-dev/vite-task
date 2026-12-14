# late_miss_reason_in_summary

A task doesn't wait for the reason of a miss that the run manifests explain. The backend holds the manifest until the task has written `output.txt`, so the task's line has no reason. The run waits for the reason when it ends, and the full summary shows it.

## `remote-cache-server start`

```
```

## `VP_REMOTE_CACHE=read-write VP_RUN_INTERNAL_HIDE_PENDING_UPLOADS=1 remote-cache-server run --github-actions vt run build`

The run stores the result for `src/a.txt` with 1, and its manifest.

```
$ vtt cp src/a.txt output.txt

[remote-cache] POST /fetch miss
[remote-cache] POST /fetch miss
[remote-cache] POST /store 200
[remote-cache] POST /store 200
```

## `vtt write-file src/a.txt 2`

```
```

## `vt cache clean`

```
```

## `vtt rm output.txt`

```
```

## `remote-cache-server run --hold-manifests-until output.txt vt run -v build`

The manifests are fetched with the lookup, whose one result fetch finds nothing. The task starts while the manifest is held, and the reason from it is in the summary.

```
$ vtt cp src/a.txt output.txt


━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━
    Vite+ Task Runner • Execution Summary
━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━

Statistics:   1 task • 0 cache hits • 1 cache miss
Performance:  0% cache hit rate

Task Details:
────────────────────────────────────────────────
  [1] remote-cache-entries#build: $ vtt cp src/a.txt output.txt ✓
      → Cache miss: input files changed
━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━
[remote-cache] POST /fetch 200 exact [-]
[remote-cache] POST /fetch miss
[remote-cache] POST /fetch miss
```

## `vt run --last-details`

The saved summary has the reason too.

```

━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━
    Vite+ Task Runner • Execution Summary
━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━

Statistics:   1 task • 0 cache hits • 1 cache miss
Performance:  0% cache hit rate

Task Details:
────────────────────────────────────────────────
  [1] remote-cache-entries#build: $ vtt cp src/a.txt output.txt ✓
      → Cache miss: input files changed
━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━
```

## `remote-cache-server stop`

```
```
