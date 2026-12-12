# unrelated_pull_request_misses_on_the_same_key

A task that names its inputs in `input` infers none, so its lookup reads no index: one fetch asks for the result by a key that every run with the same inputs computes. A pull request gets the entries of the partitions it names, so it restores no result of an unrelated pull request.

## `remote-cache-server start --pull-requests`

```
```

## `VP_REMOTE_CACHE=read-write ACTIONS_ID_TOKEN_REQUEST_TOKEN=pull-request VP_RUN_INTERNAL_HIDE_PENDING_UPLOADS=1 remote-cache-server run --github-actions vt run copy-named-inputs`

The pull request of `feature` asks for the result with one fetch, and for the manifests of `feature` and `main` to explain the miss. It stores its result with the output archive, blob 1, and a manifest in `shared:feature`, and no index entry.

```
$ vtt cp src/a.txt output.txt

[remote-cache] POST /fetch miss
[remote-cache] POST /fetch miss
[remote-cache] POST /fetch miss
[remote-cache] POST /store 200 shared:feature
[remote-cache] POST /store 200 shared:feature
```

## `vt cache clean`

As on another machine: the local store is empty.

```
```

## `VP_REMOTE_CACHE=read-write ACTIONS_ID_TOKEN_REQUEST_TOKEN=other-pull-request VP_RUN_INTERNAL_HIDE_PENDING_UPLOADS=1 remote-cache-server run --github-actions vt run copy-named-inputs`

The pull request of `other` has the same content and asks for the same key. Its fetch names `protected` and `shared:other`, so it finds no result, runs the task, and stores its own in `shared:other`.

```
$ vtt cp src/a.txt output.txt

[remote-cache] POST /fetch miss
[remote-cache] POST /fetch miss
[remote-cache] POST /fetch miss
[remote-cache] POST /store 200 shared:other
[remote-cache] POST /store 200 shared:other
```

## `vt cache clean`

As on another machine: the local store is empty.

```
```

## `VP_REMOTE_CACHE=read-write ACTIONS_ID_TOKEN_REQUEST_TOKEN=stacked-pull-request VP_RUN_INTERNAL_HIDE_PENDING_UPLOADS=1 remote-cache-server run --github-actions vt run copy-named-inputs`

A pull request stacked on `feature` asks for the same key and names `shared:feature`. Its one fetch returns the result of `feature`, blob 1, and none of `other`. It stores that result again in `shared:stacked`, naming blob 1 in place of an upload, with a manifest.

```
$ vtt cp src/a.txt output.txt ◉ remote cache hit, replaying

---
vt run: remote cache hit.
[remote-cache] POST /fetch 200 exact [shared:feature 1]
[remote-cache] GET /blob/1 200
[remote-cache] POST /store 200 shared:stacked blob 1
[remote-cache] POST /store 200 shared:stacked
```

## `remote-cache-server stop`

```
```
