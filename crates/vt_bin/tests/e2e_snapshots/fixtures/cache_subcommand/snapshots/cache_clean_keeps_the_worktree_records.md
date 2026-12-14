# cache_clean_keeps_the_worktree_records

`vt cache clean` removes the results and keeps the folder that records which files each task put into the worktree. `vt cache clean --all` removes the whole task cache folder.

## `vt run cached-task`

cache miss

```
$ vtt print-file test.txt
test content
```

## `vt cache clean`

```
```

## `vtt list-dir node_modules/.vite/task-cache`

only the worktree records are left

```
worktrees
```

## `vt run cached-task`

cache miss after clean

```
$ vtt print-file test.txt
test content
```

## `vt cache clean --all`

```
```

## `vtt stat-file node_modules/.vite/task-cache`

the folder is gone

```
node_modules/.vite/task-cache: missing
```
