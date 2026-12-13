# hit_removes_the_outputs_of_another_mode

Two modes write into an output folder that each run empties. The run of mode `b` removed what mode `a` put there, so mode `b` cleans the folder. No run showed what mode `a` does next to another mode's files, so it is taken to do the same: a hit of `a` removes what `b` left.

## `MODE=a vt run mode`

writes `out/a.txt` and `out/index.txt`

```
$ vtt fs rm out copy modes/{MODE} out
```

## `MODE=b vt run mode`

removes `out`, then writes `out/b.txt` and `out/index.txt`

```
$ vtt fs rm out copy modes/{MODE} out ○ cache miss: env 'MODE' changed, executing
```

## `MODE=a vt run mode`

a hit of the result of `a`

```
$ vtt fs rm out copy modes/{MODE} out ◉ cache hit, replaying

---
vt run: cache hit.
```

## `vtt list-dir out`

without `out/b.txt`

```
a.txt
index.txt
```

## `vtt print-file out/index.txt`

```
a
```
