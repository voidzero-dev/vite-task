# cloudflare_access_with_oidc

Custom headers configured via `cache.remote.headers` and `VP_REMOTE_CACHE_HEADER_*` are sent on `/fetch`, `/store`, and `/blob/*`, compose with GitHub Actions OIDC on uploads, and are never sent to the OIDC `/token` endpoint (which `remote-cache-server stop` enforces).

## `remote-cache-server start`

```
```

## `VP_REMOTE_CACHE=read-write VP_RUN_INTERNAL_HIDE_PENDING_UPLOADS=1 remote-cache-server run --github-actions --require-header CF-Access-Client-Id=test-id --require-header CF-Access-Client-Secret=test-secret vt run build`

Configured headers reach `/fetch`, `/blob/1` and `/store`, compose with GitHub OIDC on the last two, and never leak onto `/token`.

```
$ vtt write-file dist/output.txt built

[remote-cache] POST /fetch 404
[remote-cache] PUT /blob/1 200
[remote-cache] POST /store 200
```

## `vt cache clean`

```
```

## `vtt rm -rf dist`

```
```

## `VP_REMOTE_CACHE_HEADER_CF_ACCESS_CLIENT_ID=env-override-id VP_REMOTE_CACHE_HEADER_CF_ACCESS_CLIENT_SECRET=env-override-secret remote-cache-server run --require-header CF-Access-Client-Id=env-override-id --require-header CF-Access-Client-Secret=env-override-secret vt run build`

`VP_REMOTE_CACHE_HEADER_*` overrides configured headers and reaches both `/fetch` and `/blob/1`.

```
$ vtt write-file dist/output.txt built ◉ remote cache hit, replaying

---
vt run: remote cache hit.
[remote-cache] POST /fetch 200 [1]
[remote-cache] GET /blob/1 200
```

## `remote-cache-server stop`

```
```
