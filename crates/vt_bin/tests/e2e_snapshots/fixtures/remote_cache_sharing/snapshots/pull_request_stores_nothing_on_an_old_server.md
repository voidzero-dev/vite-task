# pull_request_stores_nothing_on_an_old_server

A version 1 server keeps the records of every run together, so a pull request reads it and stores nothing there, also where the server takes pull request uploads.

## `remote-cache-server start --old-server --pull-requests`

```
```

## `VP_REMOTE_CACHE=read-write VP_RUN_INTERNAL_HIDE_PENDING_UPLOADS=1 remote-cache-server run --github-actions vt run read`

The server refuses the first fetch, which names the classes it accepts, with a `400` that states no version. vt sends it again in version 1's shape, and the rest of its requests in that shape. A push to `main` stores its result.

```
$ vtt print-file src/a.txt
1
vt: the remote cache server implements protocol version 1, and this vt expects version 2. Upgrade the server: until then, pull requests and merge queue runs read the cache and store nothing.
[remote-cache] POST /fetch 400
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

## `VP_REMOTE_CACHE=read-write ACTIONS_ID_TOKEN_REQUEST_TOKEN=pull-request VP_RUN_INTERNAL_HIDE_PENDING_UPLOADS=1 remote-cache-server run --github-actions vt run read`

The pull request restores the push's result, and stores no manifest.

```
$ vtt print-file src/a.txt ◉ remote cache hit, replaying
1
---
vt run: remote cache hit.
vt: the remote cache server implements protocol version 1, and this vt expects version 2. Upgrade the server: until then, pull requests and merge queue runs read the cache and store nothing.
[remote-cache] POST /fetch 200 exact [-]
[remote-cache] POST /fetch 200 exact [-]
[remote-cache] POST /fetch 200 exact [-]
[remote-cache] POST /fetch 400
[remote-cache] POST /fetch miss
```

## `vtt write-file src/a.txt 2`

```
```

## `VP_REMOTE_CACHE=read-write ACTIONS_ID_TOKEN_REQUEST_TOKEN=pull-request VP_RUN_INTERNAL_HIDE_PENDING_UPLOADS=1 remote-cache-server run --github-actions vt run read`

The pull request runs the task for the new content and stores nothing.

```
$ vtt print-file src/a.txt ○ cache miss: 'src/a.txt' modified, executing
2
vt: the remote cache server implements protocol version 1, and this vt expects version 2. Upgrade the server: until then, pull requests and merge queue runs read the cache and store nothing.
[remote-cache] POST /fetch 200 exact [-]
[remote-cache] POST /fetch 400
[remote-cache] POST /fetch miss
[remote-cache] POST /fetch miss
```

## `remote-cache-server stop`

```
```
