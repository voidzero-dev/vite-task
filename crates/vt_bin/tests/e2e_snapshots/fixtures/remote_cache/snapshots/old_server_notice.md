# old_server_notice

A server states the protocol version it implements in the `VP-Remote-Cache-Protocol` header of each response, and one that predates version 2 sends no header. A run that such a server answers says once, below its summary, that the server needs an upgrade.

## `remote-cache-server start --old-server`

```
```

## `VP_REMOTE_CACHE=read-write VP_RUN_INTERNAL_HIDE_PENDING_UPLOADS=1 remote-cache-server run --github-actions vt run build`

The server holds no record yet, so each fetch gets a `404`. The answers carry no version, and the run ends with the notice.

```
$ vtt write-file dist/output.txt built

vt: the remote cache server implements protocol version 1, and this vt expects version 2. Upgrade the server: it rejects results from stacked pull requests and merge queue runs, and later vt releases need version 2.
[remote-cache] POST /fetch miss
[remote-cache] POST /fetch miss
[remote-cache] POST /fetch miss
[remote-cache] POST /store 200
[remote-cache] POST /store 200
```

## `remote-cache-server run vt run build`

A local hit makes no requests, so nothing tells this run about the server.

```
$ vtt write-file dist/output.txt built ◉ cache hit, replaying

---
vt run: cache hit.
```

## `vt cache clean`

```
```

## `remote-cache-server run vt run build`

A remote hit gets its answers from the same server, and the run ends with the notice too.

```
$ vtt write-file dist/output.txt built ◉ remote cache hit, replaying

---
vt run: remote cache hit.
vt: the remote cache server implements protocol version 1, and this vt expects version 2. Upgrade the server: it rejects results from stacked pull requests and merge queue runs, and later vt releases need version 2.
[remote-cache] POST /fetch 200 exact [1]
[remote-cache] POST /fetch miss
[remote-cache] GET /blob/1 200
```

## `remote-cache-server stop`

```
```
