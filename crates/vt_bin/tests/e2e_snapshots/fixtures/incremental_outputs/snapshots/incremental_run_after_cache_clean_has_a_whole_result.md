# incremental_run_after_cache_clean_has_a_whole_result

`vt cache clean` removes the results and keeps the record of the files each task put into the worktree. So the cache still knows which outputs go with the compiler's build info: the result of the next incremental run holds the output that run skipped, the summary has nothing to say, and a hit restores that output.

## `vt run build-explicit`

the first build writes `dist/a.js` and `dist/b.js`

```
$ tsc --incremental
```

## `vt cache clean`

the results go, the record of the worktree's files stays

```
```

## `vtt replace-file-content src/b.ts 'a + 1' 'a + 2'`

only `src/b.ts` changes

```
```

## `vt run build-explicit`

the build writes `dist/b.js` and leaves `dist/a.js`: no notice

```
$ tsc --incremental
```

## `vtt rm dist/a.js`

the output that the build skipped goes missing

```
```

## `vt run build-explicit`

a hit of that build's result

```
$ tsc --incremental ◉ cache hit, replaying

---
vt run: cache hit.
```

## `node dist/b.js`

`dist/a.js` is back

```
12
```
