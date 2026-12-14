# another_task_keeps_the_outputs_an_incremental_run_skipped

`build` and `rebuild` run the same command, so each finds the other's results. The run of `rebuild` skips `dist/a.js`, which `build` wrote, and its result still holds the file: a hit of it in `build` keeps `dist/a.js`.

## `vt run build`

the first build writes `dist/a.js` and `dist/b.js`

```
$ tsc --incremental
```

## `vtt replace-file-content src/b.ts 'a + 1' 'a + 2'`

only `src/b.ts` changes

```
```

## `vt run rebuild`

the other task writes `dist/b.js` and leaves `dist/a.js`

```
$ tsc --incremental
```

## `node dist/b.js`

```
12
```

## `vt run build`

a hit of the result that `rebuild` stored

```
$ tsc --incremental ◉ cache hit, replaying

---
vt run: cache hit.
```

## `vtt list-dir dist`

`dist/a.js` is still there

```
a.js
b.js
```

## `node dist/b.js`

and the build still runs

```
12
```
