# unreachable_endpoint

## `VP_REMOTE_CACHE=read-write VP_REMOTE_CACHE_URL=http://127.0.0.1:0/projects/test VP_RUN_INTERNAL_HIDE_PENDING_UPLOADS=1 vt run build`

Nothing can listen on port 0. The failed fetch is the miss reason, and the upload fails in the background with a warning. The task succeeds.

```
$ vtt write-file dist/output.txt built ○ cache miss: remote cache fetch failed, executing

---
vt run: remote-cache#build not uploaded to the remote cache: network error. (Run `vt run --last-details` for full details)
vt: this run knows no branch, so its remote cache index is shared with every other run that knows none. Set `cache.sharing.branch`, for example from the CI system's branch variable.
```

## `vt run --last-details`

The details include the underlying error.

```

━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━
    Vite+ Task Runner • Execution Summary
━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━

Statistics:   1 task • 0 cache hits • 1 cache miss
Performance:  0% cache hit rate

Task Details:
────────────────────────────────────────────────
  [1] remote-cache#build: $ vtt write-file dist/output.txt built ✓
      → Cache miss: remote cache fetch failed
        ↳ network error
        ↳ error sending request
        ↳ client error (Connect)
        ↳ tcp connect error
        ↳ <os error>
      ⚠ Not uploaded to the remote cache: network error
        ↳ error sending request
        ↳ client error (Connect)
        ↳ tcp connect error
        ↳ <os error>
━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━
```
