# rewritten_by_cached_task

In one `vt run`, the lookup of the first task reads `shared.txt`, then a cached task that reads it too rewrites it with content of the same size. Its cache entry must record the new content, not what the lookup read.

## `vt run tracked-first`

cache miss, records `one`

```
$ vtt print-file shared.txt
one
```

## `vt run rewrite-after-first`

`tracked-first` hits, `rewrite` misses and records `two`

```
$ vtt print-file shared.txt ◉ cache hit, replaying
one

$ vtt replace-file-content shared.txt one two

---
vt run: 1/2 cache hit (50%), 2/2 successful. (Run `vt run --last-details` for full details)
```

## `vt run rewrite`

cache hit

```
$ vtt replace-file-content shared.txt one two ◉ cache hit, replaying

---
vt run: cache hit.
```
