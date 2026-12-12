# stacked_pull_request_reads_its_base_branch

A pull request accepts the results of the branch it targets, so one stacked on another pull request reuses that one's results. It stores each result it restores that way again, in its own partition, where a pull request stacked on it finds the result.

## `remote-cache-server start --pull-requests`

```
```

## `VP_REMOTE_CACHE=read-write ACTIONS_ID_TOKEN_REQUEST_TOKEN=pull-request VP_RUN_INTERNAL_HIDE_PENDING_UPLOADS=1 remote-cache-server run --github-actions vt run copy`

A pull request for `main` stores its result with the output archive, blob 1, and an index entry for its branch `feature`.

```
$ vtt cp src/a.txt output.txt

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

## `VP_REMOTE_CACHE=read-write ACTIONS_ID_TOKEN_REQUEST_TOKEN=stacked-pull-request VP_RUN_INTERNAL_HIDE_PENDING_UPLOADS=1 remote-cache-server run --github-actions vt run copy`

A pull request stacked on `feature` reads the index of its own branch `stacked`, of `feature` and of `main`. Its fetch names `protected`, `shared:stacked` and `shared:feature`, and it restores the result the first pull request stored. It stores that result again in `shared:stacked`, naming blob 1 in place of an upload, with an index entry for `stacked` that carries the selector, and a manifest for the result it stored.

```
$ vtt cp src/a.txt output.txt ◉ remote cache hit, replaying

---
vt run: remote cache hit.
[remote-cache] POST /fetch 200 exact [shared:feature -]
[remote-cache] POST /fetch 200 exact [shared:feature 1]
[remote-cache] POST /fetch miss
[remote-cache] POST /fetch miss
[remote-cache] GET /blob/1 200
[remote-cache] POST /store 200 shared:stacked blob 1
[remote-cache] POST /store 200 shared:stacked
[remote-cache] POST /store 200 shared:stacked
```

## `vt cache clean`

As on another machine: the local store is empty.

```
```

## `VP_REMOTE_CACHE=read-write ACTIONS_ID_TOKEN_REQUEST_TOKEN=deeper-pull-request VP_RUN_INTERNAL_HIDE_PENDING_UPLOADS=1 remote-cache-server run --github-actions vt run copy`

A pull request stacked on `stacked` names `protected`, `shared:deeper` and `shared:stacked`, and no partition of `feature`. It finds the selector in the index of `stacked` and restores the copy in `shared:stacked`, which it stores again in its own partition.

```
$ vtt cp src/a.txt output.txt ◉ remote cache hit, replaying

---
vt run: remote cache hit.
[remote-cache] POST /fetch 200 exact [shared:stacked -]
[remote-cache] POST /fetch 200 exact [shared:stacked 1]
[remote-cache] POST /fetch miss
[remote-cache] POST /fetch miss
[remote-cache] GET /blob/1 200
[remote-cache] POST /store 200 shared:deeper blob 1
[remote-cache] POST /store 200 shared:deeper
[remote-cache] POST /store 200 shared:deeper
```

## `vt cache clean`

As on another machine: the local store is empty.

```
```

## `VP_REMOTE_CACHE=read-write ACTIONS_ID_TOKEN_REQUEST_TOKEN=stacked-pull-request VP_RUN_INTERNAL_HIDE_PENDING_UPLOADS=1 remote-cache-server run --github-actions vt run copy`

The pull request of `stacked` runs again. Its own partition comes first in its fetch, so it restores its own copy, and stores nothing.

```
$ vtt cp src/a.txt output.txt ◉ remote cache hit, replaying

---
vt run: remote cache hit.
[remote-cache] POST /fetch 200 exact [shared:feature -]
[remote-cache] POST /fetch 200 exact [shared:stacked -]
[remote-cache] POST /fetch 200 exact [shared:stacked 1, shared:feature 1]
[remote-cache] POST /fetch miss
[remote-cache] GET /blob/1 200
```

## `remote-cache-server stop`

```
```
