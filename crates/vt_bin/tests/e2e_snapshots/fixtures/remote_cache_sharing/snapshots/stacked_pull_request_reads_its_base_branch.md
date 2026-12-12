# stacked_pull_request_reads_its_base_branch

A pull request reads the index of the branch it targets, so one stacked on another pull request reuses that one's results.

## `remote-cache-server start --pull-requests`

```
```

## `VP_REMOTE_CACHE=read-write ACTIONS_ID_TOKEN_REQUEST_TOKEN=pull-request VP_RUN_INTERNAL_HIDE_PENDING_UPLOADS=1 remote-cache-server run --github-actions vt run read`

A pull request for `main` stores its result and an index entry for its branch `feature`.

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

## `VP_REMOTE_CACHE=read-write ACTIONS_ID_TOKEN_REQUEST_TOKEN=stacked-pull-request VP_RUN_INTERNAL_HIDE_PENDING_UPLOADS=1 remote-cache-server run --github-actions vt run read`

A pull request stacked on `feature` reads the index of its own branch `stacked`, of `feature` and of `main`, and restores the result the first pull request stored. It stores the selector again with an index entry for `stacked`, so a pull request stacked on this one finds the selector, and its manifest.

```
$ vtt print-file src/a.txt ◉ remote cache hit, replaying
1
---
vt run: remote cache hit.
[remote-cache] POST /fetch 200 exact [shared -]
[remote-cache] POST /fetch 200 exact [shared -]
[remote-cache] POST /fetch 200 exact [shared -]
[remote-cache] POST /fetch miss
[remote-cache] POST /fetch miss
[remote-cache] POST /store 200 shared
[remote-cache] POST /store 200 shared
[remote-cache] POST /store 200 shared
```

## `remote-cache-server stop`

```
```
