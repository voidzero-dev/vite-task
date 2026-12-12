# merge_queue_reads_protected_results

A merge queue run for a protected branch restores what pushes to that branch built, and stores what it builds in the partition of its commit.

## `remote-cache-server start`

```
```

## `VP_REMOTE_CACHE=read-write VP_RUN_INTERNAL_HIDE_PENDING_UPLOADS=1 remote-cache-server run --github-actions vt run read`

A push to `main` stores a `protected` result.

```
$ vtt print-file src/a.txt
1
[remote-cache] POST /fetch miss
[remote-cache] POST /fetch miss
[remote-cache] POST /store 200
[remote-cache] POST /store 200
[remote-cache] POST /store 200
```

## `vt cache clean`

As on another machine: the local store is empty.

```
```

## `VP_REMOTE_CACHE=read-write ACTIONS_ID_TOKEN_REQUEST_TOKEN=merge-queue VP_RUN_INTERNAL_HIDE_PENDING_UPLOADS=1 remote-cache-server run --github-actions vt run read`

A merge queue run for `main` reads the index of `main` and restores the `protected` result. It stored no result, so it stores no manifest.

```
$ vtt print-file src/a.txt ◉ remote cache hit, replaying
1
---
vt run: remote cache hit.
[remote-cache] POST /fetch 200 exact [-]
[remote-cache] POST /fetch 200 exact [-]
```

## `vtt write-file src/a.txt 2`

```
```

## `VP_REMOTE_CACHE=read-write ACTIONS_ID_TOKEN_REQUEST_TOKEN=merge-queue VP_RUN_INTERNAL_HIDE_PENDING_UPLOADS=1 remote-cache-server run --github-actions vt run read`

The backend takes uploads from the merge queue of `main`, and keeps its results in `queue:2222222`, the partition of the commit it builds.

```
$ vtt print-file src/a.txt ○ cache miss: 'src/a.txt' modified, executing
2
[remote-cache] POST /fetch 200 exact [-]
[remote-cache] POST /fetch miss
[remote-cache] POST /store 200 queue:2222222
[remote-cache] POST /store 200 queue:2222222
```

## `remote-cache-server stop`

```
```
