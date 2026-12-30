# untracked_task

As with `uncached_task`, but a cached task whose files aren't tracked rewrites the file.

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

## `vt run by-untracked-task`

the first two tasks hit, the last two miss and print `two`

```
$ vtt print-file shared.txt ◉ cache hit, replaying
one
$ vtt print-file shared.txt ◉ cache hit, replaying
one
$ vtt write-file shared.txt two

$ vtt print-file shared.txt other.txt ○ cache miss: 'shared.txt' modified, executing
twoother
$ vtt print-file shared.txt other.txt ○ cache miss: 'shared.txt' modified, executing
twoother
---
vt run: 2/5 cache hit (40%), 5/5 successful. (Run `vt run --last-details` for full details)
```
