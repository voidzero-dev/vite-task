# input_exclusion_keeps_file_named_like_folder

`!dist/**` excludes the folder `dist` and what is in it. The task reads a file named `dist`, which isn't in that folder, so it stays an input.

## `vtt write-file dist v1`

```
```

## `vt run read-file`

```
$ vtt print-file dist
v1
```

## `vtt write-file dist v2`

```
```

## `vt run read-file`

cache miss: the file `dist` changed

```
$ vtt print-file dist ○ cache miss: 'dist' modified, executing
v2
```
