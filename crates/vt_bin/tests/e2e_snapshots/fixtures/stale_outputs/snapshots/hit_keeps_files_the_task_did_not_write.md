# hit_keeps_files_the_task_did_not_write

The task copies `src` into `gen` without cleaning it, and its output glob matches every file in `gen`. A hit removes the files that the task wrote there and the restored result doesn't have. A file that was in `gen` before the task ran stays, though the glob matches it and an archive holds it.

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

the task writes `gen/b.txt`. The archive holds every file the glob matches: `a.txt`, `b.txt` and `notes.txt`

```
$ vtt cp -r src gen ○ cache miss: 'a.txt' removed from 'src', executing
```

## `vtt fs rename src/b.txt src/a.txt`

back to the first state

```
```

## `vt run copy`

the hit removes `gen/b.txt` and keeps `gen/notes.txt`

```
$ vtt cp -r src gen ◉ cache hit, replaying

---
vt run: cache hit.
```

## `vtt list-dir gen`

```
a.txt
notes.txt
```

## `vtt fs rename src/a.txt src/b.txt`

the second state again

```
```

## `vt run copy`

the hit restores `a.txt`, `b.txt` and `notes.txt`. `notes.txt` was there before the restore, so the task still doesn't own it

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

the hit removes `gen/b.txt` again and keeps `gen/notes.txt`

```
$ vtt cp -r src gen ◉ cache hit, replaying

---
vt run: cache hit.
```

## `vtt list-dir gen`

```
a.txt
notes.txt
```

## `vtt print-file gen/notes.txt`

```
mine
```
