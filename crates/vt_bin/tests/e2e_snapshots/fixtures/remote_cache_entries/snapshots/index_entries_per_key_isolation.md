# index_entries_per_key_isolation

The namespace keeps one entry per key. Tasks with other values of `MODE` have other index keys.

## `remote-cache-server start --entries-per-key 1`

```
```

## `VP_REMOTE_CACHE=read-write VP_RUN_INTERNAL_HIDE_PENDING_UPLOADS=1 MODE=a remote-cache-server run --github-actions vt run listed`

The index for `MODE` a lists the selector for `parts/a.txt`.

```
$ vtt print-listed list.txt
a

[remote-cache] POST /fetch miss
[remote-cache] POST /fetch miss
[remote-cache] POST /store 200
[remote-cache] POST /store 200
[remote-cache] POST /store 200
[remote-cache] POST /store 200
```

## `VP_REMOTE_CACHE=read-write VP_RUN_INTERNAL_HIDE_PENDING_UPLOADS=1 MODE=b remote-cache-server run --github-actions vt run listed`

`MODE` b has an index of its own, which gets the same selector.

```
$ vtt print-listed list.txt ○ cache miss: env 'MODE' changed, executing
a

[remote-cache] POST /fetch miss
[remote-cache] POST /store 200
[remote-cache] POST /store 200
[remote-cache] POST /store 200
[remote-cache] POST /store 200
```

## `vtt write-file list.txt parts/b.txt`

```
```

## `VP_REMOTE_CACHE=read-write VP_RUN_INTERNAL_HIDE_PENDING_UPLOADS=1 MODE=b remote-cache-server run --github-actions vt run listed`

The entry for `parts/b.txt` replaces the one for `parts/a.txt` in the index for `MODE` b.

```
$ vtt print-listed list.txt ○ cache miss: 'list.txt' modified, executing
b

[remote-cache] POST /fetch 200 exact [-]
[remote-cache] POST /fetch miss
[remote-cache] POST /store 200
[remote-cache] POST /store 200
[remote-cache] POST /store 200
[remote-cache] POST /store 200
```

## `vtt write-file list.txt parts/a.txt`

```
```

## `vt cache clean`

```
```

## `MODE=b remote-cache-server run vt run listed`

The index for `MODE` b only lists the selector for `parts/b.txt`, so the run misses.

```
$ vtt print-listed list.txt ○ cache miss: 'list.txt' modified, executing
a

[remote-cache] POST /fetch 200 exact [-]
[remote-cache] POST /fetch 200 exact [-]
[remote-cache] POST /fetch 200 exact [-]
[remote-cache] POST /fetch 200 exact [-]
[remote-cache] POST /fetch miss
[remote-cache] POST /fetch miss
[remote-cache] POST /fetch miss
```

## `MODE=a remote-cache-server run vt run listed`

The index for `MODE` a still lists its selector: entries of other keys don't take its place.

```
$ vtt print-listed list.txt ◉ remote cache hit, replaying
a

---
vt run: remote cache hit.
[remote-cache] POST /fetch 200 exact [-]
[remote-cache] POST /fetch 200 exact [-]
[remote-cache] POST /fetch miss
```

## `remote-cache-server stop`

```
```
