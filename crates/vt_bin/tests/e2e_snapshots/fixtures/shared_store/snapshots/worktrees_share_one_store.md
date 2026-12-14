# worktrees_share_one_store

With a cache directory from the program that embeds the task runner, the worktrees of a repository share one store. `VT_CACHE_DIR` stands in for the directory that `vp` passes.

## `vtt write-file main/.git/HEAD 'ref: refs/heads/main'`

```
```

## `vtt write-file main/.git/worktrees/linked/HEAD 'ref: refs/heads/feature'`

```
```

## `vtt write-file main/.git/worktrees/linked/commondir ../..`

```
```

## `vtt write-file linked/.git 'gitdir: ../main/.git/worktrees/linked'`

`main` is a checkout with a `.git` folder, and `linked` a worktree of the same repository.

```
```

## `cd main && VT_CACHE_DIR=../cache-home vt run build`

The first run in the main checkout stores its result.

```
$ vtt print-file src/a.txt
1
```

## `cd linked && VT_CACHE_DIR=../cache-home vt run build`

The worktree has the same inputs, so it hits the result the main checkout stored.

```
$ vtt print-file src/a.txt ◉ cache hit, replaying
1
---
vt run: cache hit.
```

## `cd linked && vtt write-file src/a.txt 2`

```
```

## `cd linked && VT_CACHE_DIR=../cache-home vt run build`

The miss is explained against the worktree's own last run.

```
$ vtt print-file src/a.txt ○ cache miss: 'src/a.txt' modified, executing
2
```

## `cd main && VT_CACHE_DIR=../cache-home vt run build`

The store holds both states, so the main checkout still hits.

```
$ vtt print-file src/a.txt ◉ cache hit, replaying
1
---
vt run: cache hit.
```

## `cd main && VT_CACHE_DIR=../cache-home vt cache dir`

The repository has one directory in the cache directory, named after the folder of its main checkout.

```
<workspace>/cache-home/projects/main-<id>/task-cache
```

## `cd linked && VT_CACHE_DIR=../cache-home vt cache dir`

The worktree names the same one.

```
<workspace>/cache-home/projects/main-<id>/task-cache
```

## `vtt list-dir cache-home/projects`

```
main-<id>
```

## `vtt list-dir cache-home/projects --recursive --ext .TAG`

The directory is tagged as a cache, so backup tools skip it.

```
CACHEDIR.TAG
```

## `cd linked && VT_CACHE_DIR=../cache-home vt cache clean`

One clean empties the store for every worktree.

```
```

## `cd main && VT_CACHE_DIR=../cache-home vt run build`

cache miss after clean

```
$ vtt print-file src/a.txt
1
```
