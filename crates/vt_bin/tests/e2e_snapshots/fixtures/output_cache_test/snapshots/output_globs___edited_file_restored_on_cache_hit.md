# output_globs___edited_file_restored_on_cache_hit

A cache hit leaves output files that are still in place alone, but one that was edited is restored, even if its size is the same, both right after the task ran and after an earlier hit restored it.

## `vt run build`

first run — cache miss, writes dist/output.txt

```
$ vtt write-file dist/output.txt built
```

## `vtt write-file dist/output.txt BUILT`

edit the output

```
```

## `vt run build`

second run — cache hit, restores the file

```
$ vtt write-file dist/output.txt built ◉ cache hit, replaying

---
vt run: cache hit.
```

## `vtt print-file dist/output.txt`

file restored from archive

```
built
```

## `vtt write-file dist/output.txt BUILT`

edit the restored output

```
```

## `vt run build`

third run — cache hit, restores the file again

```
$ vtt write-file dist/output.txt built ◉ cache hit, replaying

---
vt run: cache hit.
```

## `vtt print-file dist/output.txt`

file restored from archive

```
built
```

## `vt run build`

fourth run — cache hit, with the file in place

```
$ vtt write-file dist/output.txt built ◉ cache hit, replaying

---
vt run: cache hit.
```

## `vtt print-file dist/output.txt`

file still as built

```
built
```
