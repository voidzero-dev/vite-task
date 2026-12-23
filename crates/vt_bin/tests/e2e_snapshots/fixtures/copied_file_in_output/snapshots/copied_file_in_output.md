# copied_file_in_output

The task copies `src/a.txt` to `out.txt` with one call to Rust's `std::fs::copy`, which on macOS clones the file and never opens `out.txt`. The copy is still one of the task's outputs, so a cache hit restores it.

## `vt run build`

```
$ vtt cp src/a.txt out.txt
```

## `vtt rm out.txt`

remove the copy, as on a clean checkout

```
```

## `vt run build`

```
$ vtt cp src/a.txt out.txt ◉ cache hit, replaying

---
vt run: cache hit.
```

## `vtt print-file out.txt`

the cache hit restored the copy

```
copied
```
