# cached_task_after_cache_folder_is_deleted

A task that doesn't use the cache deletes the cache folder before the first cached task of the same run. `vt run` opens the cache database only for the cached task, so the folder can be deleted, and the cached task's entry is kept.

## `vt run build-after-clean`

`clean` deletes the cache folder, then `build-after-clean` is cached

```
$ vtt rm -rf node_modules/.vite/task-cache ⊘ cache disabled

$ vtt print built
built

---
vt run: 0/1 cache hit (0%), 2/2 successful. (Run `vt run --last-details` for full details)
```

## `vt run --ignore-depends-on build-after-clean`

a cache hit

```
$ vtt print built ◉ cache hit, replaying
built

---
vt run: cache hit.
```
