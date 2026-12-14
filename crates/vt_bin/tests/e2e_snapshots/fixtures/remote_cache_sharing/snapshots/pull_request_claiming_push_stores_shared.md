# pull_request_claiming_push_stores_shared

The server takes the trust class of a store from the job's token, which a pull request can't forge, and not from what the client says about the run.

## `remote-cache-server start --pull-requests`

```
```

## `VP_REMOTE_CACHE=read-write ACTIONS_ID_TOKEN_REQUEST_TOKEN=pull-request-claiming-push VP_RUN_INTERNAL_HIDE_PENDING_UPLOADS=1 remote-cache-server run --github-actions vt run read`

The job's variables say it is a push to `main`, so vt stores its result with an index entry for `main`. Its token says it is a pull request, so the backend stores every record as `shared`.

```
$ vtt print-file src/a.txt
1
[remote-cache] POST /fetch miss
[remote-cache] POST /fetch miss
[remote-cache] POST /store 200 shared
[remote-cache] POST /store 200 shared
[remote-cache] POST /store 200 shared
[remote-cache] POST /store 200 shared
```

## `vt cache clean`

As on another machine: the local store is empty.

```
```

## `VP_REMOTE_CACHE=read-write VP_RUN_INTERNAL_HIDE_PENDING_UPLOADS=1 remote-cache-server run --github-actions vt run read`

A push to `main` reads `protected` records alone. It finds none of the pull request's, runs the task, and stores its own.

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

## `remote-cache-server stop`

```
```
