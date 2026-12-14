# another_command_changes_the_build_info_between_incremental_runs

`build-explicit` and `check-explicit` run different commands that share `dist` and the compiler's build info. Both name their inputs, so the build info isn't one of them. `check-explicit` rewrites `dist/a.js`, so the next run of `build-explicit` skips a file that it no longer owns: its result holds `dist/b.js` alone and is used only where the build info is as that run left it.

## `vt run build-explicit`

the first build writes `dist/a.js` and `dist/b.js`

```
$ tsc --incremental
```

## `vtt replace-file-content src/a.ts 10 20`

only `src/a.ts` changes

```
```

## `vt run check-explicit`

the other command writes `dist/a.js`

```
$ tsc --incremental --pretty false

---
vt run: incremental-outputs-fixture#check-explicit cached for this worktree only. (Run `vt run --last-details` for full details)
```

## `vtt replace-file-content src/b.ts 'a + 1' 'a + 2'`

only `src/b.ts` changes

```
```

## `vt run build-explicit`

the build writes `dist/b.js` and leaves the `dist/a.js` of the other command

```
$ tsc --incremental ○ cache miss: 'src/a.ts' modified, executing

---
vt run: incremental-outputs-fixture#build-explicit cached for this worktree only. (Run `vt run --last-details` for full details)
```

## `node dist/b.js`

```
22
```

## `vtt replace-file-content src/a.ts 20 10`

```
```

## `vtt replace-file-content src/b.ts 'a + 2' 'a + 1'`

back to the first sources

```
```

## `vt run build-explicit`

a hit of the first build's result, which holds both outputs

```
$ tsc --incremental ◉ cache hit, replaying

---
vt run: cache hit.
```

## `node dist/b.js`

```
11
```

## `vtt replace-file-content src/a.ts 10 20`

```
```

## `vtt replace-file-content src/b.ts 'a + 1' 'a + 2'`

back to the sources of the third build

```
```

## `vt run build-explicit`

the build info isn't the one the third build left: the task runs

```
$ tsc --incremental ○ cache miss: 'tsconfig.tsbuildinfo' modified, executing
```

## `node dist/b.js`

`dist/a.js` is the one of these sources

```
22
```
