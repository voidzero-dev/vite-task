# summary_names_the_file_a_result_is_bound_to

After `vt cache clean --all` the cache no longer knows which outputs go with the compiler's build info, so the result of an incremental run is cached for this worktree only. The run's summary says so, and the details name the build info and the ways out. Once the build info is deleted, the compiler builds everything, the result is whole again, and the summary has nothing to say.

## `vt run build-explicit`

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

## `vt run build-explicit`

the build starts from build info the cache has no record of

```
$ tsc --incremental

---
vt run: incremental-outputs-fixture#build-explicit cached for this worktree only. (Run `vt run --last-details` for full details)
```

## `vt run --last-details`

the details name the build info

```

━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━
    Vite+ Task Runner • Execution Summary
━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━

Statistics:   1 task • 0 cache hits • 1 cache miss
Performance:  0% cache hit rate

Task Details:
────────────────────────────────────────────────
  [1] incremental-outputs-fixture#build-explicit: $ tsc --incremental ✓
      → Cache miss: no previous cache entry found
      ⚠ Cached for this worktree only: 'tsconfig.tsbuildinfo' was there before the run, and the cache has no full record of the outputs that go with it. Delete it once if the task can rebuild it, or list the task's outputs in `output` without `auto`.
━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━
```

## `vtt rm tsconfig.tsbuildinfo`

the build info is deleted once

```
```

## `vt run build-explicit`

a full build: its result is whole

```
$ tsc --incremental ○ cache miss: 'tsconfig.tsbuildinfo' removed from workspace root, executing
```

## `vtt replace-file-content src/b.ts 'a + 2' 'a + 3'`

only `src/b.ts` changes

```
```

## `vt run build-explicit`

an incremental build from build info the cache knows: whole too

```
$ tsc --incremental ○ cache miss: 'src/b.ts' modified, executing
```

## `vt run --last-details`

nothing about the build info

```

━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━
    Vite+ Task Runner • Execution Summary
━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━

Statistics:   1 task • 0 cache hits • 1 cache miss
Performance:  0% cache hit rate

Task Details:
────────────────────────────────────────────────
  [1] incremental-outputs-fixture#build-explicit: $ tsc --incremental ✓
      → Cache miss: 'src/b.ts' modified
━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━
```
