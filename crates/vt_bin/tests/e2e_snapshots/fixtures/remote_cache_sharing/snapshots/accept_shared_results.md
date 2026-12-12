# accept_shared_results

`cache.sharing.acceptSharedResults` lets runs on protected branches restore the results of pull requests, whatever their branch.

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
```

## `vtt write-file src/a.txt 2`

```
```

## `VP_REMOTE_CACHE=read-write ACTIONS_ID_TOKEN_REQUEST_TOKEN=pull-request VP_RUN_INTERNAL_HIDE_PENDING_UPLOADS=1 remote-cache-server run --github-actions vt run read`

The pull request stores its result for the new content, which the backend keeps in `shared:feature`.

```
$ vtt print-file src/a.txt ○ cache miss: 'src/a.txt' modified, executing
2
[remote-cache] POST /fetch 200 exact [-]
[remote-cache] POST /fetch miss
[remote-cache] POST /fetch miss
[remote-cache] POST /store 200 shared:feature
[remote-cache] POST /store 200 shared:feature
```

## `vt cache clean`

As on another machine: the local store is empty.

```
```

## `VP_REMOTE_CACHE=read-write VP_RUN_INTERNAL_HIDE_PENDING_UPLOADS=1 remote-cache-server run --github-actions vt run read`

With `cache.sharing.acceptSharedResults`, the push to `main` also names every `shared` partition, and restores the result of the pull request. It names no branch, so it doesn't store that result again in `protected`.

```
$ vtt print-file src/a.txt ◉ remote cache hit, replaying
2
---
vt run: remote cache hit.
[remote-cache] POST /fetch 200 exact [-]
[remote-cache] POST /fetch 200 exact [shared:feature -]
```

## `remote-cache-server stop`

```
```
