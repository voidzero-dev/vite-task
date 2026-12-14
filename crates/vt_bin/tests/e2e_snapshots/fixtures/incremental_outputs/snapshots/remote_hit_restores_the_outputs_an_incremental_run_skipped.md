# remote_hit_restores_the_outputs_an_incremental_run_skipped

As `hit_restores_an_output_an_incremental_run_skipped`, from the remote cache: the archive a run uploads holds the outputs it skipped.

## `remote-cache-server start`

```
```

## `VP_REMOTE_CACHE=read-write VP_RUN_INTERNAL_HIDE_PENDING_UPLOADS=1 remote-cache-server run --github-actions vt run build`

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

## `VP_REMOTE_CACHE=read-write VP_RUN_INTERNAL_HIDE_PENDING_UPLOADS=1 remote-cache-server run --github-actions vt run build`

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

## `vtt rm dist/a.js`

without the output that the last build skipped

```
```

## `VP_REMOTE_CACHE=read-write remote-cache-server run --github-actions vt run build`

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

the hit restored `dist/a.js`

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
