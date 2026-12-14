# hit_removes_the_outputs_of_another_state_with_output_globs

As `hit_removes_the_outputs_of_another_state`, for a task that names its inputs and outputs, which runs without file tracking.

## `vt run build-globs`

```
$ vtt fs rm dist copy src dist
```

## `vtt fs rename src/a.txt src/b.txt`

the inputs change: `src/a.txt` becomes `src/b.txt`

```
```

## `vt run build-globs`

the task removes `dist/a.txt` and writes `dist/b.txt`

```
$ vtt fs rm dist copy src dist ○ cache miss: 'a.txt' removed from 'src', executing
```

## `vtt fs rename src/b.txt src/a.txt`

back to the first state

```
```

## `vt run build-globs`

the first result tells nothing about `dist/b.txt`: the task runs, and removes the file

```
$ vtt fs rm dist copy src dist ○ cache miss: 'dist' holds another run's outputs, executing
```

## `vtt list-dir dist`

```
a.txt
```

## `vtt fs rename src/a.txt src/b.txt`

the second state again

```
```

## `vt run build-globs`

the hit restores `dist/b.txt` and removes `dist/a.txt`, as its run did

```
$ vtt fs rm dist copy src dist ◉ cache hit, replaying

---
vt run: cache hit.
```

## `vtt list-dir dist`

```
b.txt
```

## `vtt fs rename src/b.txt src/a.txt`

back to the first state

```
```

## `vt run build-globs`

the hit restores `dist/a.txt` and removes `dist/b.txt`, as its run did

```
$ vtt fs rm dist copy src dist ◉ cache hit, replaying

---
vt run: cache hit.
```

## `vtt list-dir dist`

```
a.txt
```
