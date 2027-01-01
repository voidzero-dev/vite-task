# incremental_outputs_of_a_run_that_was_not_replayed_count

A run that can't be replayed still counts as a newer one for the runs before it.

## `vt run incremental`

writes both files

```
$ vtt cp -u src dist
```

## `vtt replace-file-content src/y.txt 1 2`

```
```

## `vt run incremental`

writes only dist/y.txt

```
$ vtt cp -u src dist ○ cache miss: 'src/y.txt' modified, executing
```

## `vtt replace-file-content src/x.txt 1 2`

```
```

## `vt run incremental`

writes only dist/x.txt

```
$ vtt cp -u src dist ○ cache miss: 'src/x.txt' modified, executing
```

## `vtt replace-file-content src/y.txt 2 3`

```
```

## `vt run incremental`

writes only dist/y.txt

```
$ vtt cp -u src dist ○ cache miss: 'src/y.txt' modified, executing
```

## `vtt replace-file-content src/y.txt 3 2`

go back to the third state

```
```

## `vt run incremental`

the third run's outputs don't include dist/y.txt, so the task runs again, and writes only that

```
$ vtt cp -u src dist ○ cache miss: 'src/y.txt' modified, executing
```

## `vtt replace-file-content src/x.txt 2 1`

go back to the second state

```
```

## `vt run incremental`

the second run's outputs don't include dist/x.txt, which the third run wrote, so the task runs again

```
$ vtt cp -u src dist ○ cache miss: 'src/x.txt' modified, executing
```

## `vtt print-file dist/x.txt dist/y.txt`

dist/x.txt has 1 and dist/y.txt has 2

```
1
2
```
