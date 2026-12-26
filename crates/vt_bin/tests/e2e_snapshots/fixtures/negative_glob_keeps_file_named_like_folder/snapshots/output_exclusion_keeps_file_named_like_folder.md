# output_exclusion_keeps_file_named_like_folder

`!dist/**` in `output` excludes the folder `dist` and what is in it. The task writes a file named `dist`, which isn't in that folder, so it is archived and a hit restores it.

## `vt run write-file`

```
$ vtt write-file dist built
```

## `vtt rm dist`

```
```

## `vt run write-file`

cache hit restores `dist`

```
$ vtt write-file dist built ◉ cache hit, replaying

---
vt run: cache hit.
```

## `vtt print-file dist`

```
built
```
