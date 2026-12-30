# nested_run

As with `uncached_task`, but the file is rewritten by a `vt run` that is a process of its own.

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

## `vt run by-nested-process`

the first two tasks hit, the last two miss and print `two`

```
$ vtt print-file shared.txt ◉ cache hit, replaying
one
$ vtt print-file shared.txt ◉ cache hit, replaying
one
$ vtt pipe-stdin unused -- vt run write-uncached ⊘ cache disabled
$ vtt write-file shared.txt two ⊘ cache disabled


$ vtt print-file shared.txt other.txt ○ cache miss: 'shared.txt' modified, executing
twoother
$ vtt print-file shared.txt other.txt ○ cache miss: 'shared.txt' modified, executing
twoother
---
vt run: 2/4 cache hit (50%), 5/5 successful. (Run `vt run --last-details` for full details)
```
