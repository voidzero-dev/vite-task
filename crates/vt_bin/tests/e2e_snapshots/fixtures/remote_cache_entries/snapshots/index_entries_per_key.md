# index_entries_per_key

The namespace keeps two entries per key, so the index of a task lists its two newest selectors.

## `remote-cache-server start --entries-per-key 2`

```
```

## `VP_REMOTE_CACHE=read-write VP_RUN_INTERNAL_HIDE_PENDING_UPLOADS=1 remote-cache-server run --github-actions vt run listed`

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

## `vtt write-file list.txt parts/b.txt`

```
```

## `VP_REMOTE_CACHE=read-write VP_RUN_INTERNAL_HIDE_PENDING_UPLOADS=1 remote-cache-server run --github-actions vt run listed`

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

## `vtt write-file list.txt parts/c.txt`

```
```

## `VP_REMOTE_CACHE=read-write VP_RUN_INTERNAL_HIDE_PENDING_UPLOADS=1 remote-cache-server run --github-actions vt run listed`

The third index entry retires the oldest one.

```
$ vtt print-listed list.txt ○ cache miss: 'list.txt' modified, executing
c

[remote-cache] POST /fetch 200 exact [-, -]
[remote-cache] POST /fetch miss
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

## `remote-cache-server run vt run listed`

The index no longer lists the selector of the first run, so its result isn't found, although it's still stored. The miss is explained against the newest run.

```
$ vtt print-listed list.txt ○ cache miss: 'list.txt' modified, executing
a

[remote-cache] POST /fetch 200 exact [-, -]
[remote-cache] POST /fetch 200 exact [-, -]
[remote-cache] POST /fetch 200 exact [-]
[remote-cache] POST /fetch 200 exact [-]
[remote-cache] POST /fetch 200 exact [-]
[remote-cache] POST /fetch miss
[remote-cache] POST /fetch miss
[remote-cache] POST /fetch miss
[remote-cache] POST /fetch miss
```

## `vtt write-file list.txt parts/b.txt`

```
```

## `remote-cache-server run vt run listed`

The selector of the second run is still listed.

```
$ vtt print-listed list.txt ◉ remote cache hit, replaying
b

---
vt run: remote cache hit.
[remote-cache] POST /fetch 200 exact [-, -]
[remote-cache] POST /fetch 200 exact [-]
[remote-cache] POST /fetch miss
[remote-cache] POST /fetch miss
[remote-cache] POST /fetch miss
[remote-cache] POST /fetch miss
[remote-cache] POST /fetch miss
```

## `remote-cache-server stop`

```
```
