# miss_reason_from_newest_manifest

A machine without a run of its own explains a miss against the newest run manifest that lists the task. `listed` infers its inputs, so the result that the manifest names holds what each file had.

## `remote-cache-server start`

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

The result for the list that names `parts/b.txt` is stored, and the run's manifest names it.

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

## `vtt cp parts/c.txt parts/b.txt`

```
```

## `vt cache clean`

```
```

## `remote-cache-server run vt run listed`

No result matches. The miss is explained against the result that the newest run manifest names, in which `parts/b.txt` had other contents. The older run had another `list.txt`.

```
$ vtt print-listed list.txt ○ cache miss: 'parts/b.txt' modified, executing
c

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

## `remote-cache-server stop`

```
```
