# hit_keeps_an_output_changed_since

A hit removes a file the task wrote only while the file is as the task left it.

## `vt run build`

```
$ vtt fs rm out copy src out
```

## `vtt fs rename src/a.txt src/b.txt`

the inputs change: `src/a.txt` becomes `src/b.txt`

```
```

## `vt run build`

the task writes `out/b.txt`

```
$ vtt fs rm out copy src out ○ cache miss: 'a.txt' removed from 'src', executing
```

## `vtt write-file out/b.txt 'edited by hand'`

something else changes the output

```
```

## `vtt fs rename src/b.txt src/a.txt`

back to the first state

```
```

## `vt run build`

the hit restores `out/a.txt` and leaves the changed `out/b.txt`

```
$ vtt fs rm out copy src out ◉ cache hit, replaying

---
vt run: cache hit.
```

## `vtt list-dir out`

```
a.txt
b.txt
```

## `vtt print-file out/b.txt`

```
edited by hand
```
