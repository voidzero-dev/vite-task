# accept_shared_results

`cache.sharing.acceptSharedResults` lets runs on protected branches restore results from pull requests.

## `vtt replace-file-content vite-task.json '"acceptSharedResults": false' '"acceptSharedResults": true'`

```
```

## `remote-cache-server start --pull-requests`

```
```

## `VP_REMOTE_CACHE=read-write VP_RUN_INTERNAL_HIDE_PENDING_UPLOADS=1 remote-cache-server run --github-actions vt run read`

A push to `main` stores a `protected` result and an index entry for `main`.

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

## `vtt write-file src/a.txt 2`

```
```

## `VP_REMOTE_CACHE=read-write ACTIONS_ID_TOKEN_REQUEST_TOKEN=pull-request VP_RUN_INTERNAL_HIDE_PENDING_UPLOADS=1 remote-cache-server run --github-actions vt run read`

The pull request stores a `shared` result for the new content.

```
$ vtt print-file src/a.txt ○ cache miss: 'src/a.txt' modified, executing
2
[remote-cache] POST /fetch 200 exact [-]
[remote-cache] POST /fetch miss
[remote-cache] POST /fetch miss
[remote-cache] POST /fetch miss
[remote-cache] POST /store 200
[remote-cache] POST /store 200
```

## `vt cache clean`

As on another machine: the local store is empty.

```
```

## `VP_REMOTE_CACHE=read-write VP_RUN_INTERNAL_HIDE_PENDING_UPLOADS=1 remote-cache-server run --github-actions vt run read`

With `cache.sharing.acceptSharedResults`, the push to `main` also asks for a `shared` result, and restores the one from the pull request.

```
$ vtt print-file src/a.txt ◉ remote cache hit, replaying
2
---
vt run: remote cache hit.
[remote-cache] POST /fetch 200 exact [-]
[remote-cache] POST /fetch 200 exact [-]
[remote-cache] POST /fetch 200 exact [-]
[remote-cache] POST /fetch miss
[remote-cache] POST /store 200
```

## `remote-cache-server stop`

```
```
