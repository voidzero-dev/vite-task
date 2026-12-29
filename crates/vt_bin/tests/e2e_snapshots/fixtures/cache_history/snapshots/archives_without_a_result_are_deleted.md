# archives_without_a_result_are_deleted

A crash can leave an output archive that no result in the database names. Deleting the database leaves one too. A run that stores a result deletes such an archive once it's a day old, unless the run failed or was interrupted: it may have skipped tasks whose results are still needed.

## `vt run copy`

```
$ vtt cp src/x.txt copy.txt
```

## `vtt rm --ext cache.db node_modules/.vite/task-cache`

```
```

## `vtt age-files --ext .tar.zst node_modules/.vite/task-cache`

```
```

## `vt run copy-and-fail`

stores the result of its first command, then fails

**Exit code:** 1

```
$ vtt cp src/y.txt copy-y.txt

$ vtt exit 1

---
vt run: 0/2 cache hit (0%), 1/2 successful. (Run `vt run --last-details` for full details)
```

## `vtt list-dir node_modules/.vite/task-cache --ext .tar.zst --recursive`

the old archive is still there, next to the new one

```
<uuid>.tar.zst
<uuid>.tar.zst
```

## `vt run copy-and-wait`

stores the result of its first command, then is interrupted

**→ expect-milestone:** `ready`

```
$ vtt cp src/y.txt copy-y.txt

$ vtt exit-on-ctrlc
```

**← write-key:** `ctrl-c`

```
$ vtt cp src/y.txt copy-y.txt

$ vtt exit-on-ctrlc
ctrl-c received

---
vt run: 0/2 cache hit (0%), 2/2 successful. (Run `vt run --last-details` for full details)
```

## `vtt list-dir node_modules/.vite/task-cache --ext .tar.zst --recursive`

the old archive is still there, next to the two new ones

```
<uuid>.tar.zst
<uuid>.tar.zst
<uuid>.tar.zst
```

## `vtt replace-file-content src/x.txt 1 2`

```
```

## `vt run copy`

succeeds and stores a result

```
$ vtt cp src/x.txt copy.txt
```

## `vtt list-dir node_modules/.vite/task-cache --ext .tar.zst --recursive`

the old archive is gone, and those of the three results are there

```
<uuid>.tar.zst
<uuid>.tar.zst
<uuid>.tar.zst
```
