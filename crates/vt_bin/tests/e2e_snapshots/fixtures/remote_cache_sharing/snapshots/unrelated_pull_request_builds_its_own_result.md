# unrelated_pull_request_builds_its_own_result

A pull request accepts `shared` results from its own branch and its base. Another pull request's result for the same inputs isn't one of them.

## `remote-cache-server start --pull-requests`

```
```

## `VP_REMOTE_CACHE=read-write VP_RUN_INTERNAL_HIDE_PENDING_UPLOADS=1 remote-cache-server run --github-actions vt run read`

A push to `main` stores a `protected` result and an index entry for `main`, which names the task's selector.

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

The pull request of `feature` stores a result for the new content in `shared:feature`.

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

## `VP_REMOTE_CACHE=read-write ACTIONS_ID_TOKEN_REQUEST_TOKEN=other-pull-request VP_RUN_INTERNAL_HIDE_PENDING_UPLOADS=1 remote-cache-server run --github-actions vt run read`

The pull request of `other` has the same content. It finds the selector in the index of `main`, and names `protected`, `shared:other` and no other partition in its fetch. It runs the task and stores its own result.

```
$ vtt print-file src/a.txt ○ cache miss: 'src/a.txt' modified, executing
2
[remote-cache] POST /fetch 200 exact [-]
[remote-cache] POST /fetch 200 exact [-]
[remote-cache] POST /fetch 200 exact [-]
[remote-cache] POST /fetch miss
[remote-cache] POST /fetch miss
[remote-cache] POST /fetch miss
[remote-cache] POST /store 200 shared:other
[remote-cache] POST /store 200 shared:other
```

## `remote-cache-server stop`

```
```
