# tracked_input

In one `vt run`, the lookup of the first task reads `shared.txt`, an automatically tracked input, then an uncached command rewrites it with content of the same size. The second task has the same input, so it must miss, even though the first lookup's read could be reused if the file hadn't changed.

## `vt run tracked-first`

cache miss, records `one`

```
$ vtt print-file shared.txt
one
```

## `vt run tracked-second`

cache miss, records `one`

```
$ vtt print-file shared.txt other.txt
one
other
```

## `vt run tracked`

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

## `vt run tracked-second`

cache hit, since the entry saved in the last run records `two`

```
$ vtt print-file shared.txt other.txt ◉ cache hit, replaying
two
other

---
vt run: cache hit.
```
