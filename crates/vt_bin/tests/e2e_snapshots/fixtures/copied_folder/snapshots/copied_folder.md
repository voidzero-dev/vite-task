# copied_folder

The task copies the folder `src` to `out`. On macOS, it does so with one `clonefile` call, which opens nothing in either folder. The files in `out` are still outputs, and those in `src` inputs.

## `vt run build`

```
$ vtt fs copy-folder src out
```

## `vtt rm -r out`

remove the copy, as on a clean checkout

```
```

## `vtt write-file src/nested/.DS_Store `

Finder leaves these files behind; they are not inputs

```
```

## `vt run build`

```
$ vtt fs copy-folder src out ◉ cache hit, replaying

---
vt run: cache hit.
```

## `vtt print-file out/nested/b.txt`

the cache hit restored the copy

```
b
```

## `vtt rm -r out`

```
```

## `vtt write-file src/nested/b.txt changed`

change a file in the copied folder

```
```

## `vt run build`

```
$ vtt fs copy-folder src out ○ cache miss: 'src/nested/b.txt' modified, executing
```

## `vtt print-file out/nested/b.txt`

```
changed
```
