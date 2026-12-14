# hit_removes_the_outputs_of_another_state

The task removes `out` and copies `src` into it, like a build tool that cleans its output folder. Its outputs are inferred. A result tells what its run did to the files that the task wrote before: the run on the second state removed `out/a.txt`, so a hit of its result does too. The first run met no such file, so the task runs once more on the first state, and from then on a hit of either state leaves `out` as a run would.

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

the first result tells nothing about `out/b.txt`: the task runs, and removes the file

```
$ vtt fs rm out copy src out ○ cache miss: 'out' holds another run's outputs, executing
```

## `vtt list-dir out`

```
a.txt
```

## `vtt fs rename src/a.txt src/b.txt`

the second state again

```
```

## `vt run build`

the hit restores `out/b.txt` and removes `out/a.txt`, as its run did

```
$ vtt fs rm out copy src out ◉ cache hit, replaying

---
vt run: cache hit.
```

## `vtt list-dir out`

```
b.txt
```

## `vtt fs rename src/b.txt src/a.txt`

back to the first state

```
```

## `vt run build`

the hit restores `out/a.txt` and removes `out/b.txt`, as its run did

```
$ vtt fs rm out copy src out ◉ cache hit, replaying

---
vt run: cache hit.
```

## `vtt list-dir out`

```
a.txt
```
