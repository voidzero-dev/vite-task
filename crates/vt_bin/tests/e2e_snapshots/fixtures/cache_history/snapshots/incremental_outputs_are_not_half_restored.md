# incremental_outputs_are_not_half_restored

The task writes only the outputs that are out of date, so only those are the outputs of a run.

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

## `vtt replace-file-content src/y.txt 2 1`

go back to the second state

```
```

## `vt run incremental`

the second run's outputs don't include dist/y.txt, so the task runs again

```
$ vtt cp -u src dist ○ cache miss: 'src/y.txt' modified, executing
```

## `vtt print-file dist/x.txt dist/y.txt`

dist/x.txt has 2 and dist/y.txt has 1

```
2
1
```
