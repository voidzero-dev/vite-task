# hit_restores_the_outputs_of_another_mode_that_a_tool_read_and_wrote_again

A build in another mode starts from the outputs of the first mode: the tool reads each of them and writes it again in place. The result of the next build in that mode, which skips an output, holds that output too.

## `vt run build`

the first build writes `dist/a.out` and `dist/b.out`

```
$ vtt incremental-build src dist state.txt
wrote dist/a.out
wrote dist/b.out
```

## `MODE=min vt run build`

the other mode writes both outputs again, in place

```
$ vtt incremental-build src dist state.txt ○ cache miss: env 'MODE' changed, executing
wrote dist/a.out
wrote dist/b.out
```

## `vtt replace-file-content src/b.txt b1 b2`

only `src/b.txt` changes

```
```

## `MODE=min vt run build`

the build writes `dist/b.out` and leaves `dist/a.out`

```
$ vtt incremental-build src dist state.txt ○ cache miss: 'src/b.txt' modified, executing
wrote dist/b.out
```

## `vtt rm -rf dist state.txt`

the outputs and the state file go

```
```

## `MODE=min vt run build`

the inputs are the ones of the last build

```
$ vtt incremental-build src dist state.txt ◉ cache hit, replaying
wrote dist/b.out

---
vt run: cache hit.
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
a=a1+min
b=b2+min
```
