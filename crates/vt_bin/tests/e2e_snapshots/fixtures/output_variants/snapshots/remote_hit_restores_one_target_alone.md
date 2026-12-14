# remote_hit_restores_one_target_alone

As on another machine: with an empty local store and no outputs, a remote hit of the server's result restores the server alone.

## `remote-cache-server start`

```
```

## `TARGET=client VP_REMOTE_CACHE=read-write VP_RUN_INTERNAL_HIDE_PENDING_UPLOADS=1 remote-cache-server run --github-actions vt run build`

```
$ vtt fs rm dist/{TARGET} copy targets/{TARGET} dist/{TARGET}

[remote-cache] POST /fetch miss
[remote-cache] POST /fetch miss
[remote-cache] POST /store 200
[remote-cache] POST /store 200
[remote-cache] POST /store 200
[remote-cache] POST /store 200
```

## `TARGET=server VP_REMOTE_CACHE=read-write VP_RUN_INTERNAL_HIDE_PENDING_UPLOADS=1 remote-cache-server run --github-actions vt run build`

built next to the client, and stored

```
$ vtt fs rm dist/{TARGET} copy targets/{TARGET} dist/{TARGET} ○ cache miss: env 'TARGET' changed, executing

[remote-cache] POST /fetch miss
[remote-cache] POST /store 200
[remote-cache] POST /store 200
[remote-cache] POST /store 200
[remote-cache] POST /store 200
```

## `vt cache clean`

an empty local store

```
```

## `vtt rm -rf dist`

no outputs

```
```

## `TARGET=server VP_REMOTE_CACHE=read-write remote-cache-server run --github-actions vt run build`

a remote hit of the server's result

```
$ vtt fs rm dist/{TARGET} copy targets/{TARGET} dist/{TARGET} ◉ remote cache hit, replaying

---
vt run: remote cache hit.
[remote-cache] POST /fetch 200 exact [-]
[remote-cache] POST /fetch 200 exact [-]
[remote-cache] POST /fetch 200 exact [2]
[remote-cache] GET /blob/2 200
```

## `vtt list-dir dist`

the server alone

```
server
```

## `remote-cache-server stop`

```
```
