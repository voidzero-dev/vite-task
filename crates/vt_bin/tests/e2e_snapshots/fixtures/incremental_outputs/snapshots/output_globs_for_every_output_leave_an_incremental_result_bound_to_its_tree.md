# output_globs_for_every_output_leave_an_incremental_result_bound_to_its_tree

As `output_glob_for_some_outputs_leaves_an_incremental_result_bound_to_its_tree`, for a task whose `output` names `dist/**` and the build info. The globs match `dist/a.js` as the other task made it, and nothing vouches for the build info that the run went by: the result is used only where the build info is as that run left it.

## `vt run check-full`

another task builds first: the compiler writes `dist/a.js`, `dist/b.js` and its build info

```
$ tsc --incremental --pretty false
```

## `vtt replace-file-content src/b.ts 'a + 1' 'a + 2'`

only `src/b.ts` changes

```
```

## `vt run build-full`

the compiler writes `dist/b.js` and skips `dist/a.js`, going by build info that this task didn't make

```
$ tsc --incremental

---
vt run: incremental-outputs-fixture#build-full cached for this worktree only. (Run `vt run --last-details` for full details)
```

## `node dist/b.js`

```
12
```

## `vtt replace-file-content src/b.ts 'a + 2' 'a + 3'`

`src/b.ts` changes again

```
```

## `vt run build-full`

```
$ tsc --incremental ○ cache miss: 'src/b.ts' modified, executing

---
vt run: incremental-outputs-fixture#build-full cached for this worktree only. (Run `vt run --last-details` for full details)
```

## `node dist/b.js`

```
13
```

## `vtt replace-file-content src/a.ts 10 20`

`src/a.ts` changes

```
```

## `vt run check-full`

the other task builds, and writes `dist/a.js`

```
$ tsc --incremental --pretty false ○ cache miss: 'src/a.ts' modified, executing

---
vt run: incremental-outputs-fixture#check-full cached for this worktree only. (Run `vt run --last-details` for full details)
```

## `node dist/b.js`

```
23
```

## `vtt replace-file-content src/a.ts 20 10`

```
```

## `vtt replace-file-content src/b.ts 'a + 3' 'a + 2'`

back to the sources of the first run of `build-full`

```
```

## `vt run build-full`

the build info is the one the other task left: the task runs

```
$ tsc --incremental ○ cache miss: 'tsconfig.tsbuildinfo' modified, executing

---
vt run: incremental-outputs-fixture#build-full cached for this worktree only. (Run `vt run --last-details` for full details)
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
