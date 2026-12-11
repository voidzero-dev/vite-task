# explicit_authorization_suppresses_oidc

Setting `VP_REMOTE_CACHE_HEADER_AUTHORIZATION` suppresses automatic GitHub Actions OIDC authentication even when `--github-actions` sets the OIDC env vars.

## `remote-cache-server start`

```
```

## `VP_REMOTE_CACHE=read-write VP_RUN_INTERNAL_HIDE_PENDING_UPLOADS=1 VP_REMOTE_CACHE_HEADER_AUTHORIZATION=Bearer not-a-github-oidc-jwt remote-cache-server run --github-actions --require-header CF-Access-Client-Id=test-id --require-header CF-Access-Client-Secret=test-secret vt run build`

Because OIDC is suppressed, `POST /store` carries the explicit `Authorization` header instead of a GitHub OIDC token and fails with 401.

```
$ vtt write-file dist/output.txt built

---
vt run: remote-cache-headers#build not uploaded to the remote cache: HTTP status 401. (Run `vt run --last-details` for full details)
[remote-cache] POST /fetch miss
[remote-cache] POST /fetch miss
[remote-cache] POST /fetch miss
[remote-cache] POST /store 401
```

## `vt run --last-details`

```

━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━
    Vite+ Task Runner • Execution Summary
━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━

Statistics:   1 task • 0 cache hits • 1 cache miss
Performance:  0% cache hit rate

Task Details:
────────────────────────────────────────────────
  [1] remote-cache-headers#build: $ vtt write-file dist/output.txt built ✓
      → Cache miss: no previous cache entry found
      ⚠ Not uploaded to the remote cache: HTTP status 401
        ↳ Invalid credentials
━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━
```

## `remote-cache-server stop`

```
```
