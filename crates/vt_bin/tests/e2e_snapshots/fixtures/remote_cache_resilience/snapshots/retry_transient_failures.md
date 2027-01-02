# retry_transient_failures

Transient 503, connection-drop, and truncated-download errors are retried across fetch, store, and blob restore.

## `remote-cache-server start`

```
```

## `VP_REMOTE_CACHE=read-write VP_RUN_INTERNAL_HIDE_PENDING_UPLOADS=1 VP_RUN_INTERNAL_REMOTE_CACHE_NO_BACKOFF=1 remote-cache-server run --github-actions --fault /fetch=503 --fault /fetch=drop --fault /store=503 --fault /store=drop vt run build`

Fetch recovers from 503 and connection drop to receive 404. Each time the store fails, with 503 or a connection drop, the archive and the entry are sent again.

```
$ vtt write-file dist/output.txt built

[remote-cache] POST /fetch 503
[remote-cache] POST /fetch drop
[remote-cache] POST /fetch 404
[remote-cache] PUT /blob/1 200
[remote-cache] POST /store 503
[remote-cache] PUT /blob/1 200
[remote-cache] POST /store drop
[remote-cache] PUT /blob/1 200
[remote-cache] POST /store 200
```

## `vt cache clean`

```
```

## `vtt rm -rf dist`

```
```

## `VP_RUN_INTERNAL_REMOTE_CACHE_NO_BACKOFF=1 remote-cache-server run --fault /fetch=503 --fault /blob=503 --fault /blob=truncate vt run build`

Fetch retries 503 and hits the stored entry. Blob download retries 503 and a mid-stream truncation, then restores the output.

```
$ vtt write-file dist/output.txt built ◉ remote cache hit, replaying

---
vt run: remote cache hit.
[remote-cache] POST /fetch 503
[remote-cache] POST /fetch 200 [1]
[remote-cache] GET /blob/1 503
[remote-cache] GET /blob/1 truncate
[remote-cache] GET /blob/1 200
```

## `vtt print-file dist/output.txt`

The retried upload and retried download restored the output file.

```
built
```

## `vtt list-dir node_modules/.vite/task-cache --ext .tar.zst --recursive`

Only the complete archive is left.

```
<uuid>.tar.zst
```

## `remote-cache-server stop`

```
```
