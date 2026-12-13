# remote_result_is_not_used_next_to_another_modes_files

As on a machine that built mode `b` alone. The remote result of mode `a` comes from a run in an empty folder, so it tells nothing about the files of `b`. Once its archive is here, the lookup finds that it writes into `out`, next to `out/b.txt`, and the task runs.

## `remote-cache-server start`

```
```

## `MODE=a VP_REMOTE_CACHE=read-write VP_RUN_INTERNAL_HIDE_PENDING_UPLOADS=1 remote-cache-server run --github-actions vt run mode`

writes `out/a.txt` and `out/index.txt`, and stores the result

```
$ vtt fs rm out copy modes/{MODE} out

[remote-cache] POST /fetch miss
[remote-cache] POST /fetch miss
[remote-cache] POST /store 200
[remote-cache] POST /store 200
[remote-cache] POST /store 200
[remote-cache] POST /store 200
```

## `vt cache clean`

an empty local store

```
```

## `vtt rm -rf out`

no outputs

```
```

## `MODE=b VP_REMOTE_CACHE=read-write VP_RUN_INTERNAL_HIDE_PENDING_UPLOADS=1 remote-cache-server run --github-actions vt run mode`

mode `b` builds here: writes `out/b.txt` and `out/index.txt`

```
$ vtt fs rm out copy modes/{MODE} out ○ cache miss: env 'MODE' changed, executing

[remote-cache] POST /fetch 200 exact [-]
[remote-cache] POST /fetch miss
[remote-cache] POST /store 200
[remote-cache] POST /store 200
[remote-cache] POST /store 200
[remote-cache] POST /store 200
```

## `MODE=a VP_REMOTE_CACHE=read-write VP_RUN_INTERNAL_HIDE_PENDING_UPLOADS=1 remote-cache-server run --github-actions vt run mode`

the remote result of `a` would write next to `out/b.txt`: the task runs, and removes the file

```
$ vtt fs rm out copy modes/{MODE} out ○ cache miss: env 'MODE' changed, executing

[remote-cache] POST /fetch 200 exact [-]
[remote-cache] POST /fetch 200 exact [-]
[remote-cache] POST /fetch 200 exact [1]
[remote-cache] GET /blob/1 200
[remote-cache] POST /store 200
[remote-cache] POST /store 200
```

## `vtt list-dir out`

as a build of `a` leaves it

```
a.txt
index.txt
```

## `remote-cache-server stop`

```
```
