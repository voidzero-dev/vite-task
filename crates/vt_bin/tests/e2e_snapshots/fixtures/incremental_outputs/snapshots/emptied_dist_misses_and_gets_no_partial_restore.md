# emptied_dist_misses_and_gets_no_partial_restore

As `hit_keeps_what_a_failed_emit_wrote`, with both outputs removed before the last run. The result names `dist/a.js` as a file its run left in place, so it is used only where that file is: the task runs, and no hit brings `dist/b.js` back alone.

## `vtt replace-file-content src/b.ts 'a + 1' a.length`

a type error in `src/b.ts`

```
```

## `vt run build-plain`

the compiler writes `dist/a.js` and `dist/b.js`, then fails

**Exit code:** 2

```
$ tsc --incremental --pretty false
src/b.ts(3,15): error TS2339: Property 'length' does not exist on type '10'.
```

## `vtt replace-file-content src/b.ts a.length 'a + 1'`

the fix

```
```

## `vt run build-plain`

the build writes `dist/b.js` and leaves `dist/a.js`

```
$ tsc --incremental --pretty false
```

## `vtt rm dist/a.js`

```
```

## `vtt rm dist/b.js`

```
```

## `vt run build-plain`

a miss: `dist/a.js` is gone, so the compiler runs

```
$ tsc --incremental --pretty false ○ cache miss: 'a.js' removed from 'dist', executing

---
vt run: incremental-outputs-fixture#build-plain cached for this worktree only. (Run `vt run --last-details` for full details)
```

## `vtt list-dir dist`

the compiler goes by its build info and writes nothing

```
```

## `vt run build-plain`

a hit of the result of that run, which holds no file

```
$ tsc --incremental --pretty false ◉ cache hit, replaying

---
vt run: cache hit.
```

## `vtt list-dir dist`

still nothing: `dist/b.js` didn't come back alone

```
```
