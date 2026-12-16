# no_cache_does_not_open_cache

With `--no-cache`, no task uses the cache, so `vt run` neither creates the cache folder nor holds the cache database open while tasks run. A task can then delete the cache folder: on Windows, a folder that holds an open file can't be deleted.

## `vtt mkdir -p node_modules/.vite`

the cache would go under this folder

```
```

## `vt run --no-cache list-cache-folder`

the task sees no cache folder

```
$ vtt list-dir node_modules/.vite ⊘ cache disabled
```

## `vt run build`

a cached run creates the cache

```
$ vtt print built
built
```

## `vt run --no-cache remove-cache`

the task deletes the cache folder

```
$ vtt rm -rf node_modules/.vite/task-cache ⊘ cache disabled
```

## `vtt list-dir node_modules/.vite`

the run doesn't create the cache folder again

```
```
