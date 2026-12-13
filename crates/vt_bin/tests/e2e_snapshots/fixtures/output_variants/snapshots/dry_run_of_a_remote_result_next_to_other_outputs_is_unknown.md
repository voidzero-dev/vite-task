# dry_run_of_a_remote_result_next_to_other_outputs_is_unknown

Mode A's result is in the remote cache alone, and `out` holds mode B's outputs. Whether a hit of mode A's result may remove them depends on the files of its archive, which a dry run doesn't download. Its JSON shows the step as `unknown` and names the folder. The real run downloads the archive, finds that the result tells nothing about mode B's files, and runs the task.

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
[remote-cache] POST /store 200
```

## `MODE=a VP_REMOTE_CACHE=read-write VP_RUN_INTERNAL_HIDE_PENDING_UPLOADS=1 vtt pipe-stdout -- remote-cache-server run --github-actions vt run --dry-run --json mode`

mode A's result is in the remote cache: a hit, unless its archive lacks the files that are in `out`

```
[remote-cache] POST /fetch 200 exact [-]
[remote-cache] POST /fetch 200 exact [-]
[remote-cache] POST /fetch 200 exact [1]
--- stdout ---
{"$schema":"<schema>","version":1,"workspaceRoot":"<workspace>","plan":{"mode":{"package":".","name":"mode","steps":[{"program":"<vtt>","args":["fs","rm","out","copy","modes/{MODE}","out"],"cache":{"status":"unknown","baseline":{"durationMs":<ms>},"changes":[{"kind":"outputFolder","folder":"out"}]}}]}}}
```

## `MODE=a VP_REMOTE_CACHE=read-write VP_RUN_INTERNAL_REMOTE_CACHE_AWAIT_MISS_REASON=1 VP_RUN_INTERNAL_HIDE_PENDING_UPLOADS=1 remote-cache-server run --github-actions vt run mode`

with the archive here, the result tells nothing about mode B's files: the task runs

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

```
a.txt
index.txt
```

## `remote-cache-server stop`

```
```
