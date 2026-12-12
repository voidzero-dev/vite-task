# unwritable_store_runs_without_cache

A run that can't write its store goes on without a local cache.

## `vtt write-file main/blocked x`

A file where the store goes makes the store unusable.

```
```

## `cd main && VITE_CACHE_PATH=blocked vt run build`

The run says once that it keeps no local cache, and the task runs.

```
vt: can't use the task cache at <workspace>/main/blocked/v26: <os error>. This run keeps no local cache.
$ vtt print-file src/a.txt
1
```

## `cd main && VITE_CACHE_PATH=blocked vt run build`

Nothing was kept, so the task runs again.

```
vt: can't use the task cache at <workspace>/main/blocked/v26: <os error>. This run keeps no local cache.
$ vtt print-file src/a.txt
1
```

## `cd main && VITE_CACHE_PATH=blocked vt run --last-details`

No summary was saved either.

**Exit code:** 1

```
vt: can't use the task cache at <workspace>/main/blocked/v26: <os error>. This run keeps no local cache.
No previous run summary found. Run a task first to generate a summary.
```
