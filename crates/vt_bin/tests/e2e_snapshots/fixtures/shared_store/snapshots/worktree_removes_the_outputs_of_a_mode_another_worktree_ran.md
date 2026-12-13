# worktree_removes_the_outputs_of_a_mode_another_worktree_ran

`mode` empties `out`, then writes `out/<MODE>.txt` and `out/index.txt`. The run of mode `b` in the main checkout removed the files of mode `a`, and its result says so in every worktree that uses it: the worktree only ever hits, and its hit of `b` removes what its hit of `a` restored.

## `cd main && MODE=a VITE_CACHE_PATH=../store vt run mode`

writes `out/a.txt` and `out/index.txt`

```
$ vtt fs rm out mkdir out write out/{MODE}.txt {MODE} write out/index.txt {MODE}
```

## `cd main && MODE=b VITE_CACHE_PATH=../store vt run mode`

removes the files of `a`

```
$ vtt fs rm out mkdir out write out/{MODE}.txt {MODE} write out/index.txt {MODE} ○ cache miss: env 'MODE' changed, executing
```

## `cd linked && MODE=a VITE_CACHE_PATH=../store vt run mode`

the worktree hits the result of `a`

```
$ vtt fs rm out mkdir out write out/{MODE}.txt {MODE} write out/index.txt {MODE} ◉ cache hit, replaying

---
vt run: cache hit.
```

## `cd linked && MODE=b VITE_CACHE_PATH=../store vt run mode`

and the result of `b`

```
$ vtt fs rm out mkdir out write out/{MODE}.txt {MODE} write out/index.txt {MODE} ◉ cache hit, replaying

---
vt run: cache hit.
```

## `cd linked && vtt list-dir out`

without `out/a.txt`

```
b.txt
index.txt
```

## `cd linked && vtt print-file out/index.txt`

```
b
```
