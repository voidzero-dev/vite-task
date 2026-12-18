# input_exclusion_leaves_out_folder

`!out/**` excludes the folder `out` itself, so the task checking that it exists doesn't make it an input.

## `vtt mkdir out`

```
```

## `vt run stat-folder`

```
$ vtt stat-file out
out: exists
```

## `vtt rm -rf out`

```
```

## `vt run stat-folder`

cache hit: `out` is excluded

```
$ vtt stat-file out ◉ cache hit, replaying
out: exists

---
vt run: cache hit.
```
