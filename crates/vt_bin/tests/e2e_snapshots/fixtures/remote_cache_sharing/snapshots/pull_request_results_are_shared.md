# pull_request_results_are_shared

A pull request stores its results in the partition of its head branch, and lists them in the index of that branch.

## `remote-cache-server start --pull-requests`

```
```

## `VP_REMOTE_CACHE=read-write ACTIONS_ID_TOKEN_REQUEST_TOKEN=pull-request VP_RUN_INTERNAL_HIDE_PENDING_UPLOADS=1 remote-cache-server run --github-actions vt run read`

The pull request builds branch `feature` for `main`. Its lookup reads the index of both branches. The backend keeps its result in `shared:feature`, with an index entry for `feature` that carries the selector.

```
$ vtt print-file src/a.txt
1
[remote-cache] POST /fetch miss
[remote-cache] POST /fetch miss
[remote-cache] POST /fetch miss
[remote-cache] POST /fetch miss
[remote-cache] POST /store 200 shared:feature
[remote-cache] POST /store 200 shared:feature
[remote-cache] POST /store 200 shared:feature
```

## `vt cache clean`

As on another machine: the local store is empty.

```
```

## `VP_REMOTE_CACHE=read-write ACTIONS_ID_TOKEN_REQUEST_TOKEN=pull-request VP_RUN_INTERNAL_HIDE_PENDING_UPLOADS=1 remote-cache-server run --github-actions vt run read`

The index of `feature` lists the selector. One fetch names `protected` and `shared:feature`, and the run restores the result from `shared:feature`. It stored no result, so it stores no manifest.

```
$ vtt print-file src/a.txt ◉ remote cache hit, replaying
1
---
vt run: remote cache hit.
[remote-cache] POST /fetch 200 exact [shared:feature -]
[remote-cache] POST /fetch 200 exact [shared:feature -]
[remote-cache] POST /fetch miss
```

## `remote-cache-server stop`

```
```
