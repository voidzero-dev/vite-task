# incremental_outputs_of_every_newer_run_count

The newest run wrote the same file as the run to go back to, but a run between them wrote another one.

## `vt run incremental`

writes both files

```
$ vtt cp -u src dist
```

## `vtt replace-file-content src/x.txt 1 2`

```
```

## `vt run incremental`

writes only dist/x.txt

```
$ vtt cp -u src dist ○ cache miss: 'src/x.txt' modified, executing
```

## `vtt replace-file-content src/y.txt 1 2`

```
```

## `vt run incremental`

writes only dist/y.txt

```
$ vtt cp -u src dist ○ cache miss: 'src/y.txt' modified, executing
```

## `vtt replace-file-content src/x.txt 2 3`

```
```

## `vt run incremental`

writes only dist/x.txt

```
$ vtt cp -u src dist ○ cache miss: 'src/x.txt' modified, executing
```

## `vtt replace-file-content src/x.txt 3 2`

```
```

## `vtt replace-file-content src/y.txt 2 1`

go back to the second state

```
```

## `vt run incremental`

the second run's outputs don't include dist/y.txt, so the task runs again

```
$ vtt cp -u src dist ○ cache miss: 'src/x.txt' modified, executing
```

## `vtt print-file dist/x.txt dist/y.txt`

dist/x.txt has 2 and dist/y.txt has 1

```
2
1
```

## `vtt replace-file-content src/x.txt 2 1`

go back to the first state

```
```

## `vt run incremental`

cache hit: the first run's outputs include both files

```
$ vtt cp -u src dist ◉ cache hit, replaying

---
vt run: cache hit.
```

## `vtt print-file dist/x.txt dist/y.txt`

both files have 1

```
1
1
```
