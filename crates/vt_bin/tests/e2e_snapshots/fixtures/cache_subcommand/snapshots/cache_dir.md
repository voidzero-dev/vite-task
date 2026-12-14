# cache_dir

## `vt cache dir`

Without a cache directory from the program that embeds the task runner, the task cache is in the workspace.

```
<workspace>/node_modules/.vite/task-cache
```

## `VITE_CACHE_PATH=custom/cache vt cache dir`

`VITE_CACHE_PATH` names the folder. A relative path is in the current directory.

```
<workspace>/custom/cache
```
