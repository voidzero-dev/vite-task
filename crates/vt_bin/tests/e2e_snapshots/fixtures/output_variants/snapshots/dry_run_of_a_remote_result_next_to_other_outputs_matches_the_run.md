# dry_run_of_a_remote_result_next_to_other_outputs_matches_the_run

Mode A's result is in the remote cache alone, and `out` holds mode B's outputs. The result names the files of its archive, so a dry run checks it against `out` as a real run does: the result tells nothing about mode B's files, so the step would run. The JSON shows it as `changed`, with the reason that the real run prints, and the real run runs the task. Neither downloads the archive: there's no `GET /blob` request.

## `remote-cache-server start`

```
```

## `MODE=a VP_REMOTE_CACHE=read-write VP_RUN_INTERNAL_HIDE_PENDING_UPLOADS=1 remote-cache-server run --github-actions vt run mode`

mode A is built in an empty tree, and stored

```
$ vtt fs rm out copy modes/{MODE} out

[remote-cache] POST /fetch miss
[remote-cache] POST /fetch miss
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

mode B is built

```
$ vtt fs rm out copy modes/{MODE} out ○ cache miss: env 'MODE' changed, executing

[remote-cache] POST /fetch 200 exact [-]
[remote-cache] POST /fetch miss
[remote-cache] POST /store 200
[remote-cache] POST /store 200
[remote-cache] POST /store 200
```

## `MODE=a VP_REMOTE_CACHE=read-write VP_RUN_INTERNAL_HIDE_PENDING_UPLOADS=1 remote-cache-server run --github-actions vtt pipe-stdout -- vt run --dry-run --json mode`

mode A's result is in the remote cache, and neither its archive nor its run accounts for the files in `out`: the step would run

```
--- stdout ---
{"$schema":"<schema>","version":1,"workspaceRoot":"<workspace>","plan":{"mode":{"package":".","name":"mode","steps":[{"program":"<vtt>","args":["fs","rm","out","copy","modes/{MODE}","out"],"cache":{"status":"changed","changes":[{"kind":"env","name":"MODE","change":"changed"}],"changesPartial":true}}]}}}
[remote-cache] POST /fetch 200 exact [-]
[remote-cache] POST /fetch 200 exact [1]
```

## `MODE=a VP_REMOTE_CACHE=read-write VP_RUN_INTERNAL_REMOTE_CACHE_AWAIT_MISS_REASON=1 VP_RUN_INTERNAL_HIDE_PENDING_UPLOADS=1 remote-cache-server run --github-actions vt run mode`

the real run finds the same, and runs the task without downloading the archive

```
$ vtt fs rm out copy modes/{MODE} out ○ cache miss: env 'MODE' changed, executing

[remote-cache] POST /fetch 200 exact [-]
[remote-cache] POST /fetch 200 exact [1]
[remote-cache] POST /store 200
[remote-cache] POST /store 200
```

## `vtt list-dir out`

```
a.txt
index.txt
```

## `remote-cache-server stop`

```
```
