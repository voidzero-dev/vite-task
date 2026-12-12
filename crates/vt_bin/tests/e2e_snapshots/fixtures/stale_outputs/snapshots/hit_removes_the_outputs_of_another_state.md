# hit_removes_the_outputs_of_another_state

The task removes `out` and copies `src` into it, like a build tool that cleans its output folder. Its outputs are inferred. A hit leaves `out` as a run of the task would: without the file that the run on the other state wrote.

## `vt run build`

```
$ vtt fs rm out copy src out
```

## `vtt fs rename src/a.txt src/b.txt`

the inputs change: `src/a.txt` becomes `src/b.txt`

```
```

## `vt run build`

the task removes `out/a.txt` and writes `out/b.txt`

```
$ vtt fs rm out copy src out ○ cache miss: 'a.txt' removed from 'src', executing
```

## `vtt fs rename src/b.txt src/a.txt`

back to the first state

```
```

## `vt run build`

the hit restores `out/a.txt` and removes `out/b.txt`, which the last run wrote and this result doesn't have

```
$ vtt fs rm out copy src out ◉ cache hit, replaying

---
vt run: cache hit.
```

## `vtt list-dir out`

```
a.txt
```
