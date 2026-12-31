# failed_download_runs_the_task

A task that gave its slot up to download its outputs takes one again to run when the download fails.

## `remote-cache-server start`

```
```

## `VP_REMOTE_CACHE=read-write VP_RUN_INTERNAL_HIDE_PENDING_UPLOADS=1 remote-cache-server run --github-actions --summary vt run print`

Both tasks run and are uploaded.

```
$ vtt cp src/a.txt copy.txt

$ vtt print-file copy.txt
one
---
vt run: 0/2 cache hit (0%), 2/2 successful. (Run `vt run --last-details` for full details)
[remote-cache] POST /fetch 404 x2
[remote-cache] POST /store 200 x2
```

## `vt cache clean`

```
```

## `vtt rm copy.txt`

```
```

## `VP_RUN_INTERNAL_REMOTE_CACHE_NO_BACKOFF=1 remote-cache-server run --always-fail /blob=503 --summary vt run --concurrency-limit 2 print`

copy's download fails, so it runs. print then hits.

```
$ vtt cp src/a.txt copy.txt ○ cache miss: remote cache download failed, executing

$ vtt print-file copy.txt ◉ remote cache hit, replaying
one
---
vt run: 1/2 cache hit (50%, 1 remote), 2/2 successful. (Run `vt run --last-details` for full details)
[remote-cache] GET /blob/1 503 x3
[remote-cache] POST /fetch 200 exact [-] x1
[remote-cache] POST /fetch 200 exact [1] x1
```

## `remote-cache-server stop`

```
```
