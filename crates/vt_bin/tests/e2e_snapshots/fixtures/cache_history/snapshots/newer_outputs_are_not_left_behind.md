# newer_outputs_are_not_left_behind

The task empties `dist` and copies `src` to it. A hit only adds files, so a run can't be replayed if its outputs don't include those of the newer runs: here, `dist/z.txt` would stay.

## `vt run bundle`

```
$ vtt fs rm dist copy-folder src dist
```

## `vtt fs rename src/x.txt src/z.txt`

```
```

## `vt run bundle`

writes dist/z.txt instead of dist/x.txt

```
$ vtt fs rm dist copy-folder src dist ○ cache miss: 'x.txt' removed from 'src', executing
```

## `vtt fs rename src/z.txt src/x.txt`

go back to the first state

```
```

## `vt run --dry-run bundle`

cache miss, compared with the newest run

```
$ vtt fs rm dist copy-folder src dist ○ cache miss: 'x.txt' added in 'src'
```

## `vt run bundle`

the task runs again

```
$ vtt fs rm dist copy-folder src dist ○ cache miss: 'x.txt' added in 'src', executing
```

## `vtt list-dir dist`

dist/z.txt is gone

```
x.txt
y.txt
```

## `vtt list-dir node_modules/.vite/task-cache --ext .tar.zst --recursive`

the first run's result is kept, so there are three

```
<uuid>.tar.zst
<uuid>.tar.zst
<uuid>.tar.zst
```

## `vt run bundle`

cache hit

```
$ vtt fs rm dist copy-folder src dist ◉ cache hit, replaying

---
vt run: cache hit.
```
