# hit_removes_the_outputs_of_another_mode

Two modes write into an output folder that each run empties. The run of mode `b` removed what mode `a` put there, and its result says so. The first run of mode `a` found the folder empty, so its result tells nothing about the files of `b`: the task runs once more. From then on a hit of either mode removes what the other left.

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

the first result of `a` tells nothing about `out/b.txt`: the task runs, and removes the file

```
$ vtt fs rm out copy modes/{MODE} out ○ cache miss: 'out' holds another run's outputs, executing
```

## `MODE=b vt run mode`

a hit of the result of `b`

```
$ vtt fs rm out copy modes/{MODE} out ◉ cache hit, replaying

---
vt run: cache hit.
```

## `vtt list-dir out`

without `out/a.txt`

```
b.txt
index.txt
```

## `MODE=a vt run mode`

a hit of the last result of `a`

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
