# miss_reason_from_manifest

## `remote-cache-server start`

```
```

## `VP_REMOTE_CACHE=read-write VP_RUN_INTERNAL_HIDE_PENDING_UPLOADS=1 remote-cache-server run --github-actions vt run build`

```
$ vtt write-file dist/output.txt built

[remote-cache] POST /fetch miss
[remote-cache] POST /fetch miss
[remote-cache] POST /fetch miss
[remote-cache] POST /store 200
[remote-cache] POST /store 200
```

## `vt cache clean`

```
```

## `vtt replace-file-content vite-task.json built rebuilt`

```
```

## `remote-cache-server run vt run build`

No result is stored for the changed command. The newest run manifest lists the task with its earlier command, and the miss reason compares the two.

```
$ vtt write-file dist/output.txt rebuilt ○ cache miss: args changed, executing

[remote-cache] POST /fetch 200 exact [-]
[remote-cache] POST /fetch miss
[remote-cache] POST /fetch miss
[remote-cache] POST /fetch miss
[remote-cache] POST /fetch miss
```

## `remote-cache-server stop`

```
```
