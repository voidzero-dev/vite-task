# uncached_task

Lookups in one `vt run` reuse what earlier ones found about `shared.txt` only until something may have changed it. Here an uncached task rewrites it, so the later lookups must miss.

## `vt run tracked-first`

```
$ vtt print-file shared.txt
one
```

## `vt run explicit-first`

```
$ vtt print-file shared.txt
one
```

## `vt run tracked-second`

```
$ vtt print-file shared.txt other.txt
oneother
```

## `vt run explicit-second`

```
$ vtt print-file shared.txt other.txt
oneother
```

## `vt run by-uncached-task`

the first two tasks hit, the last two miss and print `two`

```
$ vtt print-file shared.txt ◉ cache hit, replaying
one
$ vtt print-file shared.txt ◉ cache hit, replaying
one
$ vtt write-file shared.txt two ⊘ cache disabled

$ vtt print-file shared.txt other.txt ○ cache miss: 'shared.txt' modified, executing
twoother
$ vtt print-file shared.txt other.txt ○ cache miss: 'shared.txt' modified, executing
twoother
---
vt run: 2/4 cache hit (50%), 5/5 successful. (Run `vt run --last-details` for full details)
```
