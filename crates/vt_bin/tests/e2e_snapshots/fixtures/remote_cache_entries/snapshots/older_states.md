# older_states

Each input state of a task has its own result, in the local store and in the remote cache. A run that returns to an earlier state hits.

## `remote-cache-server start`

```
```

## `VP_REMOTE_CACHE=read-write VP_RUN_INTERNAL_HIDE_PENDING_UPLOADS=1 remote-cache-server run --github-actions vt run build`

The result for `src/a.txt` with 1 has blob 1.

```
$ vtt cp src/a.txt output.txt

[remote-cache] POST /fetch miss
[remote-cache] POST /fetch miss
[remote-cache] POST /fetch miss
[remote-cache] POST /store 200
[remote-cache] POST /store 200
```

## `vtt write-file src/a.txt 2`

```
```

## `VP_REMOTE_CACHE=read-write VP_RUN_INTERNAL_HIDE_PENDING_UPLOADS=1 remote-cache-server run --github-actions vt run build`

The result for 2 gets a key of its own. The miss reason comes from the local store, which holds the run for 1.

```
$ vtt cp src/a.txt output.txt ○ cache miss: 'src/a.txt' modified, executing

[remote-cache] POST /fetch miss
[remote-cache] POST /fetch miss
[remote-cache] POST /store 200
[remote-cache] POST /store 200
```

## `vtt write-file src/a.txt 3`

```
```

## `VP_REMOTE_CACHE=read-write VP_RUN_INTERNAL_HIDE_PENDING_UPLOADS=1 remote-cache-server run --github-actions vt run build`

```
$ vtt cp src/a.txt output.txt ○ cache miss: 'src/a.txt' modified, executing

[remote-cache] POST /fetch miss
[remote-cache] POST /fetch miss
[remote-cache] POST /store 200
[remote-cache] POST /store 200
```

## `vtt write-file src/a.txt 1`

```
```

## `remote-cache-server run vt run build`

The local store still holds the result for 1, so this is a local hit with no requests.

```
$ vtt cp src/a.txt output.txt ◉ cache hit, replaying

---
vt run: cache hit.
```

## `vt cache clean`

```
```

## `vtt write-file src/a.txt 2`

```
```

## `remote-cache-server run vt run build`

The remote cache holds the three results. The one for 2 is found by its key, and its blob is downloaded.

```
$ vtt cp src/a.txt output.txt ◉ remote cache hit, replaying

---
vt run: remote cache hit.
[remote-cache] POST /fetch 200 exact [2]
[remote-cache] POST /fetch miss
[remote-cache] GET /blob/2 200
```

## `vtt print-file output.txt`

The outputs of the run for 2 are restored.

```
2
```

## `remote-cache-server stop`

```
```
