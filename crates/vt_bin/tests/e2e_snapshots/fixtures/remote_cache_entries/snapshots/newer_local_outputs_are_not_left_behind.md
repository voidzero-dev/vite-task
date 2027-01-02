# newer_local_outputs_are_not_left_behind

A valid local entry whose outputs don't include those of a newer one isn't a hit. The remote cache could return the same result, so it isn't asked.

## `remote-cache-server start`

```
```

## `VP_REMOTE_CACHE=read-write VP_RUN_INTERNAL_HIDE_PENDING_UPLOADS=1 remote-cache-server run --github-actions vt run bundle`

```
$ vtt fs rm dist copy-folder src dist

[remote-cache] POST /fetch 404
[remote-cache] PUT /blob/1 200
[remote-cache] POST /store 200
```

## `vtt fs rename src/a.txt src/b.txt`

```
```

## `VP_REMOTE_CACHE=read-write VP_RUN_INTERNAL_HIDE_PENDING_UPLOADS=1 remote-cache-server run --github-actions vt run bundle`

```
$ vtt fs rm dist copy-folder src dist ○ cache miss: 'a.txt' removed from 'src', executing

[remote-cache] POST /fetch 200 [1]
[remote-cache] PUT /blob/2 200
[remote-cache] POST /store 200
```

## `vtt fs rename src/b.txt src/a.txt`

go back to the first state

```
```

## `remote-cache-server run vt run bundle`

The task runs without a fetch.

```
$ vtt fs rm dist copy-folder src dist ○ cache miss: 'a.txt' added in 'src', executing
```

## `vtt list-dir dist`

```
a.txt
```

## `remote-cache-server stop`

```
```
