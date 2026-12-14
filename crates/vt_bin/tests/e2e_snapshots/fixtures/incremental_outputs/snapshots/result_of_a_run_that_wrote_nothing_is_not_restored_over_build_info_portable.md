# result_of_a_run_that_wrote_nothing_is_not_restored_over_build_info_portable

The task leaves its outputs and the compiler's build info out of its inputs. After `vt cache clean --all` a build finds everything up to date and writes nothing, so its result holds no file and doesn't name the build info. Once a later build shows that the task keeps build info, that result is no longer used next to it: the task runs.

## `vt run build-portable`

the first build writes `dist/a.js` and `dist/b.js`

```
$ tsc --incremental
```

## `vt cache clean --all`

the store is emptied with the record of the worktree's files, and the compiler's files stay

```
```

## `vt run build-portable`

nothing changed: the compiler writes nothing

```
$ tsc --incremental
```

## `vtt replace-file-content src/a.ts 10 20`

only `src/a.ts` changes

```
```

## `vt run build-portable`

the build writes `dist/a.js`

```
$ tsc --incremental ○ cache miss: 'src/a.ts' modified, executing

---
vt run: incremental-outputs-fixture#build-portable cached for this worktree only. (Run `vt run --last-details` for full details)
```

## `node dist/b.js`

```
21
```

## `vtt replace-file-content src/a.ts 20 10`

back to the first sources

```
```

## `vt run build-portable`

the result of the build that wrote nothing isn't used: the task runs

```
$ tsc --incremental ○ cache miss: 'tsconfig.tsbuildinfo' holds state the cached result doesn't cover, executing

---
vt run: incremental-outputs-fixture#build-portable cached for this worktree only. (Run `vt run --last-details` for full details)
```

## `vtt list-dir dist`

both outputs are there

```
a.js
b.js
```

## `node dist/b.js`

```
11
```
