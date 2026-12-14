# scheduled_run_stores_nothing

Only pushes and merge queue runs store results for a protected branch in the remote cache. Any other run on it reads the remote cache and stores nothing there.

## `remote-cache-server start`

```
```

## `VP_REMOTE_CACHE=read-write ACTIONS_ID_TOKEN_REQUEST_TOKEN=scheduled-main VP_RUN_INTERNAL_HIDE_PENDING_UPLOADS=1 remote-cache-server run --github-actions vt run read`

A scheduled run on `main` looks for a `protected` result. It finds none, runs the task, and stores nothing.

```
$ vtt print-file src/a.txt
1
[remote-cache] POST /fetch miss
[remote-cache] POST /fetch miss
```

## `VP_REMOTE_CACHE=read-write VP_RUN_INTERNAL_HIDE_PENDING_UPLOADS=1 remote-cache-server run --github-actions vt run read`

The scheduled run's result counts as `shared`, in the local store too. A push to `main` restores only `protected` results, so it runs the task and stores its own.

```
$ vtt print-file src/a.txt
1
[remote-cache] POST /fetch miss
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
