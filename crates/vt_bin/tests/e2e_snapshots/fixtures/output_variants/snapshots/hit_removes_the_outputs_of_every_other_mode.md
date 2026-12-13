# hit_removes_the_outputs_of_every_other_mode

Three modes write into an output folder that each run empties. The runs of `b` and `c` each removed the files of the mode before, so both clean the folder, and mode `a`, whose run found the folder empty, is taken to do the same: a hit of `a` removes what `c` left.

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

## `MODE=a vt run mode`

a hit of the result of `a`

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
