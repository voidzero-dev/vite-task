# developer_reads_ci_results_of_the_branch

A run on a developer machine reads the index of the checked-out branch and of the default branch, and accepts the results that the pull request of its branch stored. On another branch it accepts no result of that pull request.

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
[remote-cache] POST /store 200 shared:feature
[remote-cache] POST /store 200 shared:feature
[remote-cache] POST /store 200 shared:feature
```

## `vt cache clean`

As on another machine: the local store is empty.

```
```

## `remote-cache-server run vt run read`

Outside CI, the branch comes from the checkout. The run reads the index of `feature` and of `main`, names `protected` and `shared:feature` in its fetch, and restores the result from CI.

```
$ vtt print-file src/a.txt ◉ remote cache hit, replaying
1
---
vt run: remote cache hit.
[remote-cache] POST /fetch 200 exact [shared:feature -]
[remote-cache] POST /fetch 200 exact [shared:feature -]
[remote-cache] POST /fetch miss
```

## `vtt write-file .git/HEAD 'ref: refs/heads/elsewhere'`

The checkout moves to branch `elsewhere`, with the same content.

```
```

## `remote-cache-server run vt run read`

The local store holds the result as one of `shared:feature`, which a run on `elsewhere` doesn't accept. Its fetch names `protected` and `shared:elsewhere`, so it finds none in the remote cache either, and runs the task.

```
$ vtt print-file src/a.txt
1
[remote-cache] POST /fetch miss
[remote-cache] POST /fetch miss
[remote-cache] POST /fetch miss
[remote-cache] POST /fetch miss
[remote-cache] POST /fetch miss
```

## `remote-cache-server stop`

```
```
