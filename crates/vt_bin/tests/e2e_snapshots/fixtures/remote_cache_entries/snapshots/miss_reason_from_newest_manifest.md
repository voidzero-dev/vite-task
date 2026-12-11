# miss_reason_from_newest_manifest

## `remote-cache-server start`

```
```

## `VP_REMOTE_CACHE=read-write VP_RUN_INTERNAL_HIDE_PENDING_UPLOADS=1 remote-cache-server run --github-actions vt run build`

```
$ vtt cp src/a.txt output.txt

[remote-cache] POST /fetch miss
[remote-cache] POST /fetch miss
[remote-cache] POST /fetch miss
[remote-cache] POST /store 200
[remote-cache] POST /store 200
```

## `vtt write-file src/b.txt x`

```
```

## `VP_REMOTE_CACHE=read-write VP_RUN_INTERNAL_HIDE_PENDING_UPLOADS=1 remote-cache-server run --github-actions vt run build`

The result for `src/b.txt` with x is stored, and the run's manifest names it.

```
$ vtt cp src/a.txt output.txt ○ cache miss: 'b.txt' added in 'src', executing

[remote-cache] POST /fetch miss
[remote-cache] POST /fetch miss
[remote-cache] POST /store 200
[remote-cache] POST /store 200
```

## `vtt write-file src/b.txt y`

```
```

## `vt cache clean`

```
```

## `remote-cache-server run vt run build`

No result matches. The miss is explained against the result that the newest run manifest names, in which `src/b.txt` had other contents. The older run had no `src/b.txt`.

```
$ vtt cp src/a.txt output.txt ○ cache miss: 'src/b.txt' modified, executing

[remote-cache] POST /fetch 200 exact [-, -]
[remote-cache] POST /fetch 200 exact [2]
[remote-cache] POST /fetch miss
[remote-cache] POST /fetch miss
[remote-cache] POST /fetch miss
[remote-cache] POST /fetch miss
```

## `remote-cache-server stop`

```
```
