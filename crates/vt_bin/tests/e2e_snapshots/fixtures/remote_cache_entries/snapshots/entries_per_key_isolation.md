# entries_per_key_isolation

The namespace keeps one entry per key. Each task has its own key.

## `remote-cache-server start --entries-per-key 1`

```
```

## `VP_REMOTE_CACHE=read-write VP_RUN_INTERNAL_HIDE_PENDING_UPLOADS=1 remote-cache-server run --github-actions vt run bundle`

The entry for `bundle` has blob 1.

```
$ vtt fs rm dist copy-folder src dist

[remote-cache] POST /fetch 404
[remote-cache] PUT /blob/1 200
[remote-cache] POST /store 200
```

## `VP_REMOTE_CACHE=read-write VP_RUN_INTERNAL_HIDE_PENDING_UPLOADS=1 MODE=a remote-cache-server run --github-actions vt run build`

```
$ vtt cp src/a.txt output.txt

[remote-cache] POST /fetch 404
[remote-cache] PUT /blob/2 200
[remote-cache] POST /store 200
```

## `vtt write-file src/a.txt 2`

```
```

## `VP_REMOTE_CACHE=read-write VP_RUN_INTERNAL_HIDE_PENDING_UPLOADS=1 MODE=b remote-cache-server run --github-actions vt run build`

The entry for `MODE` b replaces the one for a.

```
$ vtt cp src/a.txt output.txt ○ cache miss: env 'MODE' changed, executing

[remote-cache] POST /fetch 200 [2]
[remote-cache] PUT /blob/3 200
[remote-cache] POST /store 200
```

## `vtt write-file src/a.txt 1`

```
```

## `vt cache clean`

```
```

## `MODE=a remote-cache-server run vt run build`

`build` only has its entry for b, so the run misses.

```
$ vtt cp src/a.txt output.txt ○ cache miss: env 'MODE' changed, executing

[remote-cache] POST /fetch 200 [3]
```

## `remote-cache-server run vt run bundle`

`bundle` still has its entry: those of other tasks don't take its place.

```
$ vtt fs rm dist copy-folder src dist ◉ remote cache hit, replaying

---
vt run: remote cache hit.
[remote-cache] POST /fetch 200 [1]
[remote-cache] GET /blob/1 200
```

## `remote-cache-server stop`

```
```
