# hit_keeps_the_outputs_an_incremental_run_skipped

The task's outputs are inferred from what it writes. A run that skipped an output still depends on it, so a hit of that run's result keeps the file.

## `vt run build`

the first build writes `dist/a.js` and `dist/b.js`

```
$ tsc --incremental
```

## `node dist/b.js`

```
11
```

## `vtt replace-file-content src/b.ts 'a + 1' 'a + 2'`

only `src/b.ts` changes

```
```

## `vt run build`

the build writes `dist/b.js` and leaves `dist/a.js`

```
$ tsc --incremental ○ cache miss: 'src/b.ts' modified, executing
```

## `node dist/b.js`

```
12
```

## `vt run build`

nothing changed: a hit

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
