# outputs_a_tool_read_before_it_wrote_them_come_back_with_inferred_inputs

The task's inputs are inferred too. After the outputs and the state file go, the next run leaves every output the state file describes, by a hit or by a build.

## `vt run build-auto`

the first build writes `dist/a.out` and `dist/b.out`

```
$ vtt incremental-build src dist state.txt
wrote dist/a.out
wrote dist/b.out
```

## `vtt replace-file-content src/b.txt b1 b2`

only `src/b.txt` changes

```
```

## `vt run build-auto`

the build writes `dist/b.out` and leaves `dist/a.out`

```
$ vtt incremental-build src dist state.txt ○ cache miss: 'src/b.txt' modified, executing
wrote dist/b.out
```

## `vtt rm -rf dist state.txt`

the outputs and the state file go

```
```

## `vt run build-auto`

```
$ vtt incremental-build src dist state.txt ○ cache miss: 'dist' removed from workspace root, executing
wrote dist/a.out
wrote dist/b.out
```

## `vtt list-dir dist`

both outputs are there

```
a.out
b.out
```

## `vtt print-file state.txt`

and the state file describes both

```
a=a1
b=b2
```
