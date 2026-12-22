# explicit_input

In one `vt run`, the lookup of the first task reads `shared.txt`, which its `input` names, then an uncached command rewrites it with content of the same size. The second task has the same input, so it must miss, even though the first lookup's read could be reused if the file hadn't changed.

## `vt run explicit-first`

cache miss, records `one`

```
$ vtt print-file shared.txt
one
```

## `vt run explicit-second`

cache miss, records `one`

```
$ vtt print-file shared.txt other.txt
one
other
```

## `vt run explicit`

the first task hits, the second misses and prints `two`

```
$ vtt print-file shared.txt ◉ cache hit, replaying
one

$ vtt replace-file-content shared.txt one two ⊘ cache disabled

$ vtt print-file shared.txt other.txt ○ cache miss: 'shared.txt' modified, executing
two
other

---
vt run: 1/2 cache hit (50%), 3/3 successful. (Run `vt run --last-details` for full details)
```

## `vt run explicit-second`

cache hit, since the entry saved in the last run records `two`

```
$ vtt print-file shared.txt other.txt ◉ cache hit, replaying
two
other

---
vt run: cache hit.
```
