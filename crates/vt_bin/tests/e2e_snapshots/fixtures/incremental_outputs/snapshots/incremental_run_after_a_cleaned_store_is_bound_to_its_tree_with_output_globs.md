# incremental_run_after_a_cleaned_store_is_bound_to_its_tree_with_output_globs

As `incremental_run_after_a_cleaned_store_is_bound_to_its_tree_explicit`, for a task whose `output` also names `dist/**`. The globs match the outputs that the compiler made earlier. They don't show that those files go with the build info of the tree, so the result of an incremental run is still used only where the build info is as its run left it.

## `vt run build-explicit-globs`

the first build writes `dist/a.js` and `dist/b.js`

```
$ tsc --incremental
```

## `vt cache clean --all`

the store is emptied with the record of the worktree's files, and the compiler's files stay

```
```

## `vtt replace-file-content src/b.ts 'a + 1' 'a + 2'`

only `src/b.ts` changes

```
```

## `vt run build-explicit-globs`

the build writes `dist/b.js` and leaves `dist/a.js`, which the cache doesn't know

```
$ tsc --incremental

---
vt run: incremental-outputs-fixture#build-explicit-globs cached for this worktree only. (Run `vt run --last-details` for full details)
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

---
vt run: incremental-outputs-fixture#build-explicit-globs cached for this worktree only. (Run `vt run --last-details` for full details)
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

the build info isn't the one the second build left: the task runs

```
$ tsc --incremental ○ cache miss: 'tsconfig.tsbuildinfo' modified, executing

---
vt run: incremental-outputs-fixture#build-explicit-globs cached for this worktree only. (Run `vt run --last-details` for full details)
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
