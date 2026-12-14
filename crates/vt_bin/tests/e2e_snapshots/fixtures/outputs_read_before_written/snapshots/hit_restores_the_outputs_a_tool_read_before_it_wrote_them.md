# hit_restores_the_outputs_a_tool_read_before_it_wrote_them

The task lists its inputs. The result of a build that skipped an output holds that output too, so a hit of it leaves every output the state file describes.

## `vt run build`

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

## `vt run build`

the build writes `dist/b.out` and leaves `dist/a.out`

```
$ vtt incremental-build src dist state.txt ○ cache miss: 'src/b.txt' modified, executing
wrote dist/b.out
```

## `vtt rm -rf dist state.txt`

the outputs and the state file go

```
```

## `vt run build`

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
a=a1
b=b2
```
