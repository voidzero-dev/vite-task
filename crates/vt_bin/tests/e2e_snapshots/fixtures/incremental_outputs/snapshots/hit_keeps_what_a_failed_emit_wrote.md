# hit_keeps_what_a_failed_emit_wrote

The compiler reports a type error and still writes `dist/a.js` and `dist/b.js`. After the fix it writes `dist/b.js` alone. The result of that run holds `dist/b.js` and names `dist/a.js` as a file its run left in place: a hit of it keeps both.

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

## `vtt list-dir dist`

```
a.js
b.js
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

## `vt run build-plain`

nothing changed: a hit

```
$ tsc --incremental --pretty false ◉ cache hit, replaying

---
vt run: cache hit.
```

## `vtt list-dir dist`

both files are there

```
a.js
b.js
```

## `node dist/b.js`

and the build runs

```
11
```
