# retry_transient_failures

Transient 503, 429, connection-drop, and truncated-download errors are retried across fetch, store, and blob restore.

## `remote-cache-server start`

```
```

## `VP_REMOTE_CACHE=read-write VP_RUN_INTERNAL_HIDE_PENDING_UPLOADS=1 VP_RUN_INTERNAL_REMOTE_CACHE_NO_BACKOFF=1 remote-cache-server run --github-actions --fault /fetch=503 --fault /fetch=drop --fault /store=503 --fault /store=429 --fault /store=drop vt run build`

The lookup's first fetch recovers from 503 and a connection drop. The result's store retries 503, 429, and a connection drop, re-streaming the output archive until 200. The manifest's store follows.

```
$ vtt write-file dist/output.txt built

[remote-cache] POST /fetch 503
[remote-cache] POST /fetch drop
[remote-cache] POST /fetch miss
[remote-cache] POST /fetch miss
[remote-cache] POST /fetch miss
[remote-cache] POST /store 503
[remote-cache] POST /store 429
[remote-cache] POST /store drop
[remote-cache] POST /store 200
[remote-cache] POST /store 200
```

## `vt cache clean`

```
```

## `vtt rm -rf dist`

```
```

## `VP_RUN_INTERNAL_REMOTE_CACHE_NO_BACKOFF=1 remote-cache-server run --fault /fetch=503 --fault /blob=503 --fault /blob=truncate vt run build`

One of the lookup's fetches retries 503, and the lookup hits the stored result. Blob download retries 503 and a mid-stream truncation, then restores the output.

```
$ vtt write-file dist/output.txt built ◉ remote cache hit, replaying

---
vt run: remote cache hit.
[remote-cache] POST /fetch 200 exact [1]
[remote-cache] POST /fetch 503
[remote-cache] POST /fetch miss
[remote-cache] GET /blob/1 503
[remote-cache] GET /blob/1 truncate
[remote-cache] GET /blob/1 200
```

## `vtt print-file dist/output.txt`

The retried upload and retried download restored the output file.

```
built
```

## `vtt list-dir node_modules/.vite/task-cache --ext .tmp --recursive`

No temporary download file was left behind after the truncated attempt.

```
```

## `remote-cache-server stop`

```
```
