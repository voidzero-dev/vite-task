# reverted_input_hits

A task keeps the results of its last runs, so going back to an earlier state of its inputs replays that run.

## `vt run copy`

```
$ vtt cp src/x.txt copy.txt
```

## `vtt replace-file-content src/x.txt 1 2`

```
```

## `vt run copy`

cache miss, input changed

```
$ vtt cp src/x.txt copy.txt ○ cache miss: 'src/x.txt' modified, executing
```

## `vtt replace-file-content src/x.txt 2 1`

```
```

## `vt run copy`

cache hit from the first run

```
$ vtt cp src/x.txt copy.txt ◉ cache hit, replaying

---
vt run: cache hit.
```

## `vtt print-file copy.txt`

the first run's output is restored

```
1
```

## `vtt replace-file-content src/x.txt 1 2`

```
```

## `vt run copy`

cache hit from the second run

```
$ vtt cp src/x.txt copy.txt ◉ cache hit, replaying

---
vt run: cache hit.
```
