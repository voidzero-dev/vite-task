# remote_hit_restores_an_incremental_build_into_an_empty_worktree

The task leaves its outputs and the compiler's build info out of its inputs, so a worktree without them finds the result of an incremental run. The restore brings every output that run left: the one it wrote and the one it skipped.

## `remote-cache-server start`

```
```

## `VP_REMOTE_CACHE=read-write VP_RUN_INTERNAL_HIDE_PENDING_UPLOADS=1 remote-cache-server run --github-actions vt run build-portable`

the first build writes `dist/a.js` and `dist/b.js`

```
$ tsc --incremental

[remote-cache] POST /fetch miss
[remote-cache] POST /fetch miss
[remote-cache] POST /store 200
[remote-cache] POST /store 200
[remote-cache] POST /store 200
[remote-cache] POST /store 200
```

## `vtt replace-file-content src/b.ts 'a + 1' 'a + 2'`

only `src/b.ts` changes

```
```

## `VP_REMOTE_CACHE=read-write VP_RUN_INTERNAL_HIDE_PENDING_UPLOADS=1 remote-cache-server run --github-actions vt run build-portable`

the build writes `dist/b.js` alone, and its result is stored

```
$ tsc --incremental ○ cache miss: 'src/b.ts' modified, executing

[remote-cache] POST /fetch 200 exact [-]
[remote-cache] POST /fetch miss
[remote-cache] POST /store 200
[remote-cache] POST /store 200
[remote-cache] POST /store 200
[remote-cache] POST /store 200
```

## `vt cache clean`

As on another machine: an empty local store

```
```

## `vtt rm -rf dist`

no outputs

```
```

## `vtt rm tsconfig.tsbuildinfo`

and no build info

```
```

## `VP_REMOTE_CACHE=read-write remote-cache-server run --github-actions vt run build-portable`

a remote hit of the last build's result

```
$ tsc --incremental ◉ remote cache hit, replaying

---
vt run: remote cache hit.
[remote-cache] POST /fetch 200 exact [-, -]
[remote-cache] POST /fetch 200 exact [-]
[remote-cache] POST /fetch 200 exact [-]
[remote-cache] POST /fetch 200 exact [2]
[remote-cache] POST /fetch miss
[remote-cache] GET /blob/2 200
```

## `vtt list-dir dist`

the hit restored both files

```
a.js
b.js
```

## `node dist/b.js`

```
12
```

## `remote-cache-server stop`

```
```
