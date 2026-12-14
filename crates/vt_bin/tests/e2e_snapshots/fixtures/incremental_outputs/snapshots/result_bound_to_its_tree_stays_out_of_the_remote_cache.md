# result_bound_to_its_tree_stays_out_of_the_remote_cache

After `vt cache clean` the result of an incremental run holds only what that run wrote, and goes with the build info of this worktree alone. Another machine has neither the build info nor the outputs the run skipped, so the result isn't uploaded.

## `remote-cache-server start`

```
```

## `VP_REMOTE_CACHE=read-write VP_RUN_INTERNAL_HIDE_PENDING_UPLOADS=1 remote-cache-server run --github-actions vt run build-portable`

the first build writes `dist/a.js` and `dist/b.js`, and its result is uploaded

```
$ tsc --incremental

[remote-cache] POST /fetch miss
[remote-cache] POST /fetch miss
[remote-cache] POST /store 200
[remote-cache] POST /store 200
[remote-cache] POST /store 200
[remote-cache] POST /store 200
```

## `vt cache clean`

the local store is emptied, and the compiler's files stay

```
```

## `vtt replace-file-content src/b.ts 'a + 1' 'a + 2'`

only `src/b.ts` changes

```
```

## `VP_REMOTE_CACHE=read-write VP_RUN_INTERNAL_HIDE_PENDING_UPLOADS=1 remote-cache-server run --github-actions vt run build-portable`

the build writes `dist/b.js` alone, and nothing is uploaded

```
$ tsc --incremental ○ cache miss: 'src/b.ts' modified, executing

---
vt run: incremental-outputs-fixture#build-portable cached for this worktree only. (Run `vt run --last-details` for full details)
[remote-cache] POST /fetch 200 exact [-]
[remote-cache] POST /fetch 200 exact [-]
[remote-cache] POST /fetch 200 exact [-]
[remote-cache] POST /fetch 200 exact [1]
[remote-cache] POST /fetch miss
```

## `node dist/b.js`

```
12
```

## `VP_REMOTE_CACHE=read-write VP_RUN_INTERNAL_HIDE_PENDING_UPLOADS=1 remote-cache-server run --github-actions vt run build-portable`

a hit of the result in the local store, where the build info is as that build left it

```
$ tsc --incremental ◉ cache hit, replaying

---
vt run: cache hit.
```

## `remote-cache-server stop`

```
```
