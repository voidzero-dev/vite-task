# output_globs___last_8_results_are_kept

A task keeps its 8 most recently used results. One more replaces the least recently used result and removes its archive.

## `vtt write-file src/main.ts 1`

```
```

## `vt run build`

```
$ vtt write-file dist/output.txt built
```

## `vtt write-file src/main.ts 2`

```
```

## `vt run build`

```
$ vtt write-file dist/output.txt built ○ cache miss: 'src/main.ts' modified, executing
```

## `vtt write-file src/main.ts 3`

```
```

## `vt run build`

```
$ vtt write-file dist/output.txt built ○ cache miss: 'src/main.ts' modified, executing
```

## `vtt write-file src/main.ts 4`

```
```

## `vt run build`

```
$ vtt write-file dist/output.txt built ○ cache miss: 'src/main.ts' modified, executing
```

## `vtt write-file src/main.ts 5`

```
```

## `vt run build`

```
$ vtt write-file dist/output.txt built ○ cache miss: 'src/main.ts' modified, executing
```

## `vtt write-file src/main.ts 6`

```
```

## `vt run build`

```
$ vtt write-file dist/output.txt built ○ cache miss: 'src/main.ts' modified, executing
```

## `vtt write-file src/main.ts 7`

```
```

## `vt run build`

```
$ vtt write-file dist/output.txt built ○ cache miss: 'src/main.ts' modified, executing
```

## `vtt write-file src/main.ts 8`

```
```

## `vt run build`

```
$ vtt write-file dist/output.txt built ○ cache miss: 'src/main.ts' modified, executing
```

## `vtt list-dir node_modules/.vite/task-cache --ext .tar.zst --recursive`

one archive per result

```
<uuid>.tar.zst
<uuid>.tar.zst
<uuid>.tar.zst
<uuid>.tar.zst
<uuid>.tar.zst
<uuid>.tar.zst
<uuid>.tar.zst
<uuid>.tar.zst
```

## `vtt write-file src/main.ts 9`

```
```

## `vt run build`

cache miss: the ninth result replaces the first

```
$ vtt write-file dist/output.txt built ○ cache miss: 'src/main.ts' modified, executing
```

## `vtt list-dir node_modules/.vite/task-cache --ext .tar.zst --recursive`

still eight archives

```
<uuid>.tar.zst
<uuid>.tar.zst
<uuid>.tar.zst
<uuid>.tar.zst
<uuid>.tar.zst
<uuid>.tar.zst
<uuid>.tar.zst
<uuid>.tar.zst
```

## `vtt write-file src/main.ts 2`

```
```

## `vt run build`

cache hit: the second result is kept

```
$ vtt write-file dist/output.txt built ◉ cache hit, replaying

---
vt run: cache hit.
```

## `vtt write-file src/main.ts 1`

```
```

## `vt run build`

cache miss: the first result is gone

```
$ vtt write-file dist/output.txt built ○ cache miss: 'src/main.ts' modified, executing
```
