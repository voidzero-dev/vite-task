# hit_never_removes_a_file_it_only_checked

A failed run in `main` wrote `dist/marker.txt`, and the next run left it, so that run's result is used only where the file is there. `linked` has a file of its own with the same content. A hit there checks the file and doesn't take it for the cache's: a later hit of another result leaves it.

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

two worktrees of one repository share a store

```
```

## `cd main && VT_CACHE_DIR=../cache-home vt run gen`

writes `dist/app.txt`

```
$ node gen.mjs
```

## `vtt write-file main/mode.txt fail`

```
```

## `cd main && VT_CACHE_DIR=../cache-home vt run gen`

writes `dist/marker.txt` and fails

**Exit code:** 1

```
$ node gen.mjs ○ cache miss: 'mode.txt' modified, executing
```

## `vtt write-file main/mode.txt new`

```
```

## `cd main && VT_CACHE_DIR=../cache-home vt run gen`

writes `dist/app.txt` and leaves `dist/marker.txt`

```
$ node gen.mjs ○ cache miss: 'mode.txt' modified, executing
```

## `vtt write-file linked/dist/marker.txt `

the other worktree has a file of its own at that path

```
```

## `vtt write-file linked/mode.txt new`

```
```

## `cd linked && VT_CACHE_DIR=../cache-home vt run gen`

a hit of the last result: `dist/marker.txt` is there with the same content

```
$ node gen.mjs ◉ cache hit, replaying

---
vt run: cache hit.
```

## `vtt write-file linked/mode.txt old`

```
```

## `cd linked && VT_CACHE_DIR=../cache-home vt run gen`

a hit of the first result, which doesn't name the file

```
$ node gen.mjs ◉ cache hit, replaying

---
vt run: cache hit.
```

## `vtt list-dir linked/dist`

`dist/marker.txt` is still there

```
app.txt
marker.txt
```
