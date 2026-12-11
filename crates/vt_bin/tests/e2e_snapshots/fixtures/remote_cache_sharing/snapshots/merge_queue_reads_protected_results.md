# merge_queue_reads_protected_results

A merge queue builds the commit that becomes the head of its target branch, so its runs read and write as pushes to that branch do.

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
[remote-cache] POST /store 200
```

## `vt cache clean`

As on another machine: the local store is empty.

```
```

## `VP_REMOTE_CACHE=read-write ACTIONS_ID_TOKEN_REQUEST_TOKEN=merge-queue VP_RUN_INTERNAL_HIDE_PENDING_UPLOADS=1 remote-cache-server run --github-actions vt run read`

A merge queue run for `main` reads the index of `main` and restores the `protected` result.

```
$ vtt print-file src/a.txt ◉ remote cache hit, replaying
1
---
vt run: remote cache hit.
[remote-cache] POST /fetch 200 exact [-]
[remote-cache] POST /fetch 200 exact [-]
[remote-cache] POST /fetch 200 exact [-]
[remote-cache] POST /store 403
```

## `vtt write-file src/a.txt 2`

```
```

## `VP_REMOTE_CACHE=read-write ACTIONS_ID_TOKEN_REQUEST_TOKEN=merge-queue VP_RUN_INTERNAL_HIDE_PENDING_UPLOADS=1 remote-cache-server run --github-actions vt run read`

Its own results count as `protected`. This backend takes uploads only from pushes, so it rejects them.

```
$ vtt print-file src/a.txt ○ cache miss: 'src/a.txt' modified, executing
2
---
vt run: remote-cache-sharing#read not uploaded to the remote cache: HTTP status 403. (Run `vt run --last-details` for full details)
[remote-cache] POST /fetch 200 exact [-]
[remote-cache] POST /fetch miss
[remote-cache] POST /store 403
```

## `remote-cache-server stop`

```
```
