# hit_keeps_the_outputs_an_incremental_run_skipped_with_output_globs

As `hit_keeps_the_outputs_an_incremental_run_skipped`, for a task whose `output` also names `dist/**`.

## `vt run build-globs`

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

## `vt run build-globs`

```
$ tsc --incremental ○ cache miss: 'src/b.ts' modified, executing
```

## `vt run build-globs`

nothing changed: a hit

```
$ tsc --incremental ◉ cache hit, replaying

---
vt run: cache hit.
```

## `vtt list-dir dist`

```
a.js
b.js
```

## `node dist/b.js`

```
12
```
