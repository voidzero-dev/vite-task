# developer_reads_ci_results_of_the_branch

A run on a developer machine reads the index of the checked-out branch and of the default branch.

## `vtt write-file .git/HEAD 'ref: refs/heads/feature'`

The checkout is on branch `feature`.

```
```

## `remote-cache-server start --pull-requests`

```
```

## `VP_REMOTE_CACHE=read-write ACTIONS_ID_TOKEN_REQUEST_TOKEN=pull-request VP_RUN_INTERNAL_HIDE_PENDING_UPLOADS=1 remote-cache-server run --github-actions vt run read`

CI builds the pull request of `feature` and stores its result.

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

## `remote-cache-server run vt run read`

Outside CI, the branch comes from the checkout. The run reads the index of `feature` and of `main`, and restores the result from CI.

```
$ vtt print-file src/a.txt ◉ remote cache hit, replaying
1
---
vt run: remote cache hit.
[remote-cache] POST /fetch 200 exact [shared -]
[remote-cache] POST /fetch 200 exact [shared -]
[remote-cache] POST /fetch 200 exact [shared -]
[remote-cache] POST /fetch miss
```

## `remote-cache-server stop`

```
```
