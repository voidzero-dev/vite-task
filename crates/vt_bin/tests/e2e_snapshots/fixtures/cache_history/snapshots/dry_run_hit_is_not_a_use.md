# dry_run_hit_is_not_a_use

A miss is explained against the run used last. A hit in a dry run is no use of it.

## `vt run copy`

x is 1 and y is 1

```
$ vtt cp src/x.txt copy.txt
```

## `vtt replace-file-content src/x.txt 1 2`

```
```

## `vt run copy`

x is 2 and y is 1

```
$ vtt cp src/x.txt copy.txt ○ cache miss: 'src/x.txt' modified, executing
```

## `vtt replace-file-content src/x.txt 2 1`

go back to the first state

```
```

## `vt run --dry-run copy`

cache hit from the first run

```
$ vtt cp src/x.txt copy.txt ◉ cache hit

---
vt run: cache hit, nothing was run.
```

## `vtt replace-file-content src/y.txt 1 2`

```
```

## `vt run --dry-run copy`

compared with the second run: x changed

```
$ vtt cp src/x.txt copy.txt ○ cache miss: 'src/x.txt' modified
```

## `vtt replace-file-content src/y.txt 2 1`

go back to the first state

```
```

## `vt run copy`

cache hit from the first run

```
$ vtt cp src/x.txt copy.txt ◉ cache hit, replaying

---
vt run: cache hit.
```

## `vtt replace-file-content src/y.txt 1 2`

```
```

## `vt run --dry-run copy`

compared with the first run: y changed

```
$ vtt cp src/x.txt copy.txt ○ cache miss: 'src/y.txt' modified
```
