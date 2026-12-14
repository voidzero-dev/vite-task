# hit_removes_the_outputs_of_every_other_mode

Three modes write into an output folder that each run empties. The runs of `b` and `c` each removed the files of the mode before, and their results say so: a hit of either removes what another mode left. Mode `a` runs once more next to another mode's files, and then a hit of it does the same.

## `MODE=a vt run mode`

writes `out/a.txt` and `out/index.txt`

```
$ vtt fs rm out copy modes/{MODE} out
```

## `MODE=b vt run mode`

removes the files of `a`

```
$ vtt fs rm out copy modes/{MODE} out ○ cache miss: env 'MODE' changed, executing
```

## `MODE=c vt run mode`

removes the files of `b`

```
$ vtt fs rm out copy modes/{MODE} out ○ cache miss: env 'MODE' changed, executing
```

## `MODE=b vt run mode`

a hit of the result of `b`

```
$ vtt fs rm out copy modes/{MODE} out ◉ cache hit, replaying

---
vt run: cache hit.
```

## `vtt list-dir out`

without `out/c.txt`

```
b.txt
index.txt
```

## `MODE=a vt run mode`

the first result of `a` tells nothing about `out/b.txt`: the task runs, and removes the file

```
$ vtt fs rm out copy modes/{MODE} out ○ cache miss: 'out' holds another run's outputs, executing
```

## `MODE=c vt run mode`

a hit of the result of `c`

```
$ vtt fs rm out copy modes/{MODE} out ◉ cache hit, replaying

---
vt run: cache hit.
```

## `vtt list-dir out`

without `out/a.txt`

```
c.txt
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

without `out/c.txt`

```
a.txt
index.txt
```

## `vtt print-file out/index.txt`

```
a
```
