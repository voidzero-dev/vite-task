# read_write

## `remote-cache-server start`

```
```

## `VP_REMOTE_CACHE=read-write VP_RUN_INTERNAL_HIDE_PENDING_UPLOADS=1 remote-cache-server run --github-actions vt run build`

The task names its inputs, so its lookup is one fetch, which finds no result. No run manifest explains the miss. The run stores the result alone, and then its manifest. vt run waits for both after the task finishes.

```
$ vtt write-file dist/output.txt built

[remote-cache] POST /fetch miss
[remote-cache] POST /fetch miss
[remote-cache] POST /store 200
[remote-cache] POST /store 200
```

## `VP_REMOTE_CACHE=read-write remote-cache-server run --github-actions vt run build`

A local hit makes no requests.

```
$ vtt write-file dist/output.txt built ◉ cache hit, replaying

---
vt run: cache hit.
```

## `remote-cache-server stop`

```
```
