# reverted_inferred_input_hits

## `vt run print`

```
$ vtt print-file src/x.txt
1
```

## `vtt replace-file-content src/x.txt 1 2`

```
```

## `vt run print`

cache miss, input changed

```
$ vtt print-file src/x.txt ○ cache miss: 'src/x.txt' modified, executing
2
```

## `vtt replace-file-content src/x.txt 2 1`

```
```

## `vt run print`

cache hit from the first run

```
$ vtt print-file src/x.txt ◉ cache hit, replaying
1

---
vt run: cache hit.
```
