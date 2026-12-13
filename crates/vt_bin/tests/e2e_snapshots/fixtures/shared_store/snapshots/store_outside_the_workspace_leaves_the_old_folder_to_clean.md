# store_outside_the_workspace_leaves_the_old_folder_to_clean

A store in the cache directory leaves behind the folder that earlier versions kept in the workspace. `vt cache clean` removes that folder and the repository's results, and keeps the repository's record of the files that tasks put into each worktree.

## `vtt write-file main/.git/HEAD 'ref: refs/heads/main'`

```
```

## `cd main && vt run build`

Without a cache directory, the store is in the workspace.

```
$ vtt print-file src/a.txt
1
```

## `cd main && vtt list-dir node_modules/.vite`

```
task-cache
```

## `cd main && VT_CACHE_DIR=../cache-home vt run build`

With one, the run uses the repository's store and doesn't read the folder in the workspace, so it misses.

```
$ vtt print-file src/a.txt
1
```

## `cd main && VT_CACHE_DIR=../cache-home vt cache clean`

Cleaning removes the repository's results and the folder in the workspace.

```
```

## `cd main && vtt list-dir node_modules/.vite`

The folder in the workspace is gone.

```
```

## `vtt list-dir cache-home/projects --recursive --ext .db`

So is the repository's results database. The worktree records stay.

```
worktrees.db
```
