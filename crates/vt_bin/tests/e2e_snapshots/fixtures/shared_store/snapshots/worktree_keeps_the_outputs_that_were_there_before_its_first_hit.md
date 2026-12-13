# worktree_keeps_the_outputs_that_were_there_before_its_first_hit

`emit` copies `pending` into `dist`, like an incremental tool that writes only the outputs whose sources changed. The worktree gets its `dist` as a copy, so the store knows none of the files there. A hit takes them into the worktree's record: the result of the next run holds the output that the run left, and a hit of it brings both back.

## `cd main && VITE_CACHE_PATH=../store vt run emit`

writes `dist/a.txt` and `dist/b.txt`

```
$ vtt fs copy pending dist
```

## `vtt cp -r main/dist linked/dist`

the worktree gets the outputs as a copy

```
```

## `cd linked && VITE_CACHE_PATH=../store vt run emit`

a hit, over the files that were there

```
$ vtt fs copy pending dist ◉ cache hit, replaying

---
vt run: cache hit.
```

## `cd linked && vtt rm pending/a.txt`

only `b.txt` is left to write

```
```

## `cd linked && VITE_CACHE_PATH=../store vt run emit`

writes `dist/b.txt` and leaves `dist/a.txt`

```
$ vtt fs copy pending dist ○ cache miss: 'a.txt' removed from 'pending', executing
```

## `cd linked && vtt rm dist/a.txt`

```
```

## `cd linked && vtt rm dist/b.txt`

```
```

## `cd linked && VITE_CACHE_PATH=../store vt run emit`

a hit of the last run's result

```
$ vtt fs copy pending dist ◉ cache hit, replaying

---
vt run: cache hit.
```

## `cd linked && vtt list-dir dist`

both files are back

```
a.txt
b.txt
```
