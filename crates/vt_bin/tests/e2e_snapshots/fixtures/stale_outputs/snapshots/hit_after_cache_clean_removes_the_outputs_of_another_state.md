# hit_after_cache_clean_removes_the_outputs_of_another_state

`vt cache clean` removes the results and keeps the record of the files each task put into the worktree. A hit after it, here from the remote cache, still removes the file of the other state, as the run of its result did. Without the record, `dist/a.txt` would be a file that no run is known to have made, and the hit would leave it.

## `remote-cache-server start`

```
```

## `VP_REMOTE_CACHE=read-write VP_RUN_INTERNAL_HIDE_PENDING_UPLOADS=1 remote-cache-server run --github-actions vt run build-globs`

the task writes `dist/a.txt`, and its result is uploaded

```
$ vtt fs rm dist copy src dist

[remote-cache] POST /fetch miss
[remote-cache] POST /fetch miss
[remote-cache] POST /store 200
[remote-cache] POST /store 200
```

## `vtt fs rename src/a.txt src/b.txt`

the inputs change: `src/a.txt` becomes `src/b.txt`

```
```

## `VP_REMOTE_CACHE=read-write VP_RUN_INTERNAL_HIDE_PENDING_UPLOADS=1 remote-cache-server run --github-actions vt run build-globs`

the task removes `dist` and writes `dist/b.txt`: its result tells that the run emptied `dist`

```
$ vtt fs rm dist copy src dist ○ cache miss: 'a.txt' removed from 'src', executing

[remote-cache] POST /fetch miss
[remote-cache] POST /store 200
[remote-cache] POST /store 200
```

## `vtt fs rename src/b.txt src/a.txt`

back to the first state

```
```

## `VP_REMOTE_CACHE=read-write VP_RUN_INTERNAL_HIDE_PENDING_UPLOADS=1 remote-cache-server run --github-actions vt run build-globs`

the first result tells nothing about `dist/b.txt`, so the task runs without downloading its archive: it removes `dist` and writes `dist/a.txt`

```
$ vtt fs rm dist copy src dist ○ cache miss: 'dist' holds another run's outputs, executing

[remote-cache] POST /fetch 200 exact [1]
[remote-cache] POST /store 200
[remote-cache] POST /store 200
```

## `vt cache clean`

the results go, the record of the worktree's files stays

```
```

## `vtt fs rename src/a.txt src/b.txt`

the second state again

```
```

## `VP_REMOTE_CACHE=read-write remote-cache-server run --github-actions vt run build-globs`

a remote hit of the second state's result, which removes `dist/a.txt`

```
$ vtt fs rm dist copy src dist ◉ remote cache hit, replaying

---
vt run: remote cache hit.
[remote-cache] POST /fetch 200 exact [2]
[remote-cache] GET /blob/2 200
```

## `vtt list-dir dist`

```
b.txt
```

## `remote-cache-server stop`

```
```
