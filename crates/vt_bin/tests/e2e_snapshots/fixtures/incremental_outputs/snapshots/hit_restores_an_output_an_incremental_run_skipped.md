# hit_restores_an_output_an_incremental_run_skipped

A result holds every output its run depends on, the ones the run skipped too: a hit brings back a skipped output that went missing.

## `vt run build`

the first build writes `dist/a.js` and `dist/b.js`

```
$ tsc --incremental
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

## `vtt rm dist/a.js`

the output that the last build skipped goes missing

```
```

## `vt run build`

a hit of the last build's result

```
$ tsc --incremental ◉ cache hit, replaying

---
vt run: cache hit.
```

## `vtt list-dir dist`

`dist/a.js` is back

```
a.js
b.js
```

## `node dist/b.js`

```
12
```
