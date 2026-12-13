# incremental_run_after_a_cleaned_store_stays_whole_with_output_globs

The task names its inputs, so the compiler's build info isn't one of them, and its output globs match everything the compiler writes besides the build info. After `vt cache clean` the cache no longer knows which outputs the compiler made earlier, and the archive of an incremental run still holds them: the globs match them. So the result isn't tied to the build info of its tree, and a later hit restores every output with the build info they go with.

## `vt run build-explicit-globs`

the first build writes `dist/a.js` and `dist/b.js`

```
$ tsc --incremental
```

## `vt cache clean`

the store is emptied, and the compiler's files stay

```
```

## `vtt replace-file-content src/b.ts 'a + 1' 'a + 2'`

only `src/b.ts` changes

```
```

## `vt run build-explicit-globs`

the build writes `dist/b.js`, and its archive takes `dist/a.js` too, which the globs match

```
$ tsc --incremental
```

## `node dist/b.js`

```
12
```

## `vtt replace-file-content src/a.ts 10 20`

only `src/a.ts` changes

```
```

## `vt run build-explicit-globs`

the build writes `dist/a.js`

```
$ tsc --incremental ○ cache miss: 'src/a.ts' modified, executing
```

## `node dist/b.js`

```
22
```

## `vtt replace-file-content src/a.ts 20 10`

back to the sources of the second build

```
```

## `vt run build-explicit-globs`

a hit of the second build's result, which holds both outputs and the build info

```
$ tsc --incremental ◉ cache hit, replaying

---
vt run: cache hit.
```

## `vtt list-dir dist`

both outputs are there

```
a.js
b.js
```

## `node dist/b.js`

`dist/a.js` is the one of these sources

```
12
```
