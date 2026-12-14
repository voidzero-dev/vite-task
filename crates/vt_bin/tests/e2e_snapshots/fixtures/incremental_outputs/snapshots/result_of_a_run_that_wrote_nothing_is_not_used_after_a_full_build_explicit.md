# result_of_a_run_that_wrote_nothing_is_not_used_after_a_full_build_explicit

The task names its inputs, so the compiler's build info isn't one of them. Another task built the project, so the first run of this task finds everything up to date and writes nothing: its result holds no file. After the outputs and the build info are gone, a full build makes new build info, which that result doesn't hold. Next to it the result isn't used: the task runs.

## `vt run check-explicit`

another task builds first: the compiler writes `dist/a.js`, `dist/b.js` and its build info

```
$ tsc --incremental --pretty false
```

## `vt run build-explicit`

nothing changed: the compiler writes nothing

```
$ tsc --incremental
```

## `vtt rm -rf dist`

the outputs are removed

```
```

## `vtt rm tsconfig.tsbuildinfo`

and the build info

```
```

## `vtt replace-file-content src/a.ts 10 20`

`src/a.ts` changes

```
```

## `vt run build-explicit`

a full build: the compiler writes both outputs and new build info

```
$ tsc --incremental ○ cache miss: 'src/a.ts' modified, executing
```

## `node dist/b.js`

```
21
```

## `vtt replace-file-content src/a.ts 20 10`

back to the first sources

```
```

## `vt run build-explicit`

the result of the run that wrote nothing doesn't hold the build info that is in the tree: the task runs

```
$ tsc --incremental ○ cache miss: 'tsconfig.tsbuildinfo' holds state the cached result doesn't cover, executing
```

## `node dist/b.js`

`dist/a.js` is the one of these sources

```
11
```
