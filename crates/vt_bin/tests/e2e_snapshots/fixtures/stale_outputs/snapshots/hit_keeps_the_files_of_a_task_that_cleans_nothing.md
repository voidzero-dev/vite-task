# hit_keeps_the_files_of_a_task_that_cleans_nothing

The task copies `src` into `gen` without cleaning it, and its output glob matches every file in `gen`. A run on the first state leaves the `gen/b.txt` of the second state where it is, so a hit does too. The first result comes from a run that met no such file and tells nothing about it: next to `gen/b.txt` the task runs once more. A file that something else put into `gen` stays as well, though the glob matches it and an archive holds it.

## `vt run copy`

```
$ vtt cp -r src gen
```

## `vtt write-file gen/notes.txt mine`

a file the task doesn't write, which the output glob matches

```
```

## `vtt fs rename src/a.txt src/b.txt`

the inputs change: `src/a.txt` becomes `src/b.txt`

```
```

## `vt run copy`

the task writes `gen/b.txt` and leaves `gen/a.txt`. The archive holds every file the glob matches: `a.txt`, `b.txt` and `notes.txt`

```
$ vtt cp -r src gen ○ cache miss: 'a.txt' removed from 'src', executing
```

## `vtt fs rename src/b.txt src/a.txt`

back to the first state

```
```

## `vt run copy`

the first result tells nothing about `gen/b.txt`: the task runs, and leaves the file

```
$ vtt cp -r src gen ○ cache miss: 'gen' holds another run's outputs, executing
```

## `vtt list-dir gen`

```
a.txt
b.txt
notes.txt
```

## `vtt fs rename src/a.txt src/b.txt`

the second state again

```
```

## `vt run copy`

a hit of the second state's result. `notes.txt` was there before the restore, so the task still doesn't own it

```
$ vtt cp -r src gen ◉ cache hit, replaying

---
vt run: cache hit.
```

## `vtt fs rename src/b.txt src/a.txt`

back to the first state

```
```

## `vt run copy`

a hit of the last result keeps `gen/b.txt` and `gen/notes.txt`

```
$ vtt cp -r src gen ◉ cache hit, replaying

---
vt run: cache hit.
```

## `vtt list-dir gen`

```
a.txt
b.txt
notes.txt
```

## `vtt print-file gen/notes.txt`

```
mine
```
