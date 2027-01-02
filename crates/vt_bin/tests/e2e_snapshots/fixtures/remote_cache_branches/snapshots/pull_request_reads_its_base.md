# pull_request_reads_its_base

A stacked pull request reads the results of the branch below it. The default branch reads neither.

## `remote-cache-server start --pull-requests`

```
```

## `VP_REMOTE_CACHE=read-write VP_RUN_INTERNAL_HIDE_PENDING_UPLOADS=1 GITHUB_HEAD_REF=feat-1 GITHUB_BASE_REF=main ACTIONS_ID_TOKEN_REQUEST_TOKEN=pull-request remote-cache-server run --github-actions vt run build`

A pull request from `feat-1` into `main`.

```
$ vtt cp src/a.txt output.txt

[remote-cache] POST /fetch 404
[remote-cache] PUT /blob/1 200
[remote-cache] POST /store 200
```

## `vt cache clean`

```
```

## `VP_REMOTE_CACHE=read-write VP_RUN_INTERNAL_HIDE_PENDING_UPLOADS=1 GITHUB_HEAD_REF=feat-2 GITHUB_BASE_REF=feat-1 ACTIONS_ID_TOKEN_REQUEST_TOKEN=pull-request remote-cache-server run --github-actions vt run build`

A pull request from `feat-2` into `feat-1` hits what the first one stored.

```
$ vtt cp src/a.txt output.txt ◉ remote cache hit, replaying

---
vt run: remote cache hit.
[remote-cache] POST /fetch 200 [] [1] []
[remote-cache] GET /blob/1 200
```

## `vt cache clean`

```
```

## `remote-cache-server run --github-actions vt run build`

On `main`, the task runs, although `feat-1` has the same result.

```
$ vtt cp src/a.txt output.txt

[remote-cache] POST /fetch 404
```

## `remote-cache-server stop`

```
```
