# dry_run_of_a_remote_result_over_its_own_outputs_is_a_hit

After `vt cache clean` the result of mode A is in the remote cache alone, and `out` still holds the files that its run wrote, which the worktree's record names. The result names the files of its archive, and they are the files in `out`. So a dry run shows a hit without downloading the archive, and the real run takes the hit.

## `remote-cache-server start`

```
```

## `MODE=a VP_REMOTE_CACHE=read-write VP_RUN_INTERNAL_HIDE_PENDING_UPLOADS=1 remote-cache-server run --github-actions vt run mode`

mode A is built, and stored

```
$ vtt fs rm out copy modes/{MODE} out

[remote-cache] POST /fetch miss
[remote-cache] POST /fetch miss
[remote-cache] POST /store 200
[remote-cache] POST /store 200
[remote-cache] POST /store 200
```

## `vt cache clean`

the results go: `out` and the record of its files stay

```
```

## `MODE=a VP_REMOTE_CACHE=read-write VP_RUN_INTERNAL_HIDE_PENDING_UPLOADS=1 remote-cache-server run --github-actions vtt pipe-stdout -- vt run --dry-run --json mode`

the result's archive holds every file that is in `out`: a hit, and no `GET /blob` request

```
--- stdout ---
{"$schema":"<schema>","version":1,"workspaceRoot":"<workspace>","plan":{"mode":{"package":".","name":"mode","steps":[{"program":"<vtt>","args":["fs","rm","out","copy","modes/{MODE}","out"],"cache":{"status":"hit","baseline":{"durationMs":<ms>}}}]}}}
[remote-cache] POST /fetch 200 exact [-]
[remote-cache] POST /fetch 200 exact [1]
```

## `MODE=a VP_REMOTE_CACHE=read-write VP_RUN_INTERNAL_HIDE_PENDING_UPLOADS=1 remote-cache-server run --github-actions vt run mode`

the real run takes the hit

```
$ vtt fs rm out copy modes/{MODE} out ◉ remote cache hit, replaying

---
vt run: remote cache hit.
[remote-cache] POST /fetch 200 exact [-]
[remote-cache] POST /fetch 200 exact [1]
[remote-cache] GET /blob/1 200
```

## `vtt list-dir out`

```
a.txt
index.txt
```

## `remote-cache-server stop`

```
```
