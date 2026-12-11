# pull_request_results_are_shared

A pull request stores its results as `shared` and lists them in the index of its own branch.

## `remote-cache-server start --pull-requests`

```
```

## `VP_REMOTE_CACHE=read-write ACTIONS_ID_TOKEN_REQUEST_TOKEN=pull-request VP_RUN_INTERNAL_HIDE_PENDING_UPLOADS=1 remote-cache-server run --github-actions vt run read`

The pull request builds branch `feature` for `main`. Its lookup reads the index of both branches. Its result is stored as `shared`, with the selector and an index entry for `feature`.

```
$ vtt print-file src/a.txt
1
[remote-cache] POST /fetch miss
[remote-cache] POST /fetch miss
[remote-cache] POST /fetch miss
[remote-cache] POST /fetch miss
[remote-cache] POST /store 200 shared
[remote-cache] POST /store 200 shared
[remote-cache] POST /store 200 shared
[remote-cache] POST /store 200 shared
```

## `vt cache clean`

As on another machine: the local store is empty.

```
```

## `VP_REMOTE_CACHE=read-write ACTIONS_ID_TOKEN_REQUEST_TOKEN=pull-request VP_RUN_INTERNAL_HIDE_PENDING_UPLOADS=1 remote-cache-server run --github-actions vt run read`

The index of `feature` lists the selector. One fetch asks for `protected` and `shared` results, and the run restores the `shared` one. It stores its manifest.

```
$ vtt print-file src/a.txt ◉ remote cache hit, replaying
1
---
vt run: remote cache hit.
[remote-cache] POST /fetch 200 exact [shared -]
[remote-cache] POST /fetch 200 exact [shared -]
[remote-cache] POST /fetch 200 exact [shared -]
[remote-cache] POST /fetch miss
[remote-cache] POST /store 200 shared
```

## `remote-cache-server stop`

```
```
