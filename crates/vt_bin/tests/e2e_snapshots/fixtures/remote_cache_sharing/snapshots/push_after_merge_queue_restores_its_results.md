# push_after_merge_queue_restores_its_results

The push that moves a protected branch to the commit its merge queue built restores the queue's results, and stores them again in `protected` with their index entries, where every run reads them.

## `remote-cache-server start --pull-requests`

```
```

## `VP_REMOTE_CACHE=read-write ACTIONS_ID_TOKEN_REQUEST_TOKEN=merge-queue VP_RUN_INTERNAL_HIDE_PENDING_UPLOADS=1 remote-cache-server run --github-actions vt run copy`

The merge queue builds the commit and stores its result with the output archive, blob 1, an index entry for `main` and a manifest, all in `queue:2222222`.

```
$ vtt cp src/a.txt output.txt

[remote-cache] POST /fetch miss
[remote-cache] POST /fetch miss
[remote-cache] POST /store 200 queue:2222222
[remote-cache] POST /store 200 queue:2222222
[remote-cache] POST /store 200 queue:2222222
```

## `vt cache clean`

As on another machine: the local store is empty.

```
```

## `VP_REMOTE_CACHE=read-write ACTIONS_ID_TOKEN_REQUEST_TOKEN=main-push-after-queue VP_RUN_INTERNAL_HIDE_PENDING_UPLOADS=1 remote-cache-server run --github-actions vt run copy`

The push moves `main` to that commit. Its fetch names `protected` and `queue:2222222`, and it restores the queue's result. It stores the result again in `protected`, naming blob 1 in place of an upload, with the index entry that the queue's partition alone held, and a manifest for the result it stored.

```
$ vtt cp src/a.txt output.txt ◉ remote cache hit, replaying

---
vt run: remote cache hit.
[remote-cache] POST /fetch 200 exact [queue:2222222 -]
[remote-cache] POST /fetch 200 exact [queue:2222222 1]
[remote-cache] GET /blob/1 200
[remote-cache] POST /store 200 blob 1
[remote-cache] POST /store 200
[remote-cache] POST /store 200
```

## `vt cache clean`

As on another machine: the local store is empty.

```
```

## `VP_REMOTE_CACHE=read-write ACTIONS_ID_TOKEN_REQUEST_TOKEN=pull-request VP_RUN_INTERNAL_HIDE_PENDING_UPLOADS=1 remote-cache-server run --github-actions vt run copy`

A pull request names no `queue` partition. It finds the selector and the result in `protected`, where the push stored them.

```
$ vtt cp src/a.txt output.txt ◉ remote cache hit, replaying

---
vt run: remote cache hit.
[remote-cache] POST /fetch 200 exact [-]
[remote-cache] POST /fetch 200 exact [1]
[remote-cache] POST /fetch miss
[remote-cache] GET /blob/1 200
```

## `remote-cache-server stop`

```
```
