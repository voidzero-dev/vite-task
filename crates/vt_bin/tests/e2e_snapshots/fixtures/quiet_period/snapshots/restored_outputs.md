# restored_outputs

As with `uncached_task`, but a cache hit rewrites the file, by restoring it.

## `vt run write-cached`

cache miss, records `shared.txt` as its output

```
$ vtt write-file shared.txt two
```

## `vtt write-file shared.txt one`

```
```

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

## `vt run by-cached-task`

the first three tasks hit, the last two miss and print `two`

```
$ vtt print-file shared.txt ◉ cache hit, replaying
one
$ vtt print-file shared.txt ◉ cache hit, replaying
one
$ vtt write-file shared.txt two ◉ cache hit, replaying

$ vtt print-file shared.txt other.txt ○ cache miss: 'shared.txt' modified, executing
twoother
$ vtt print-file shared.txt other.txt ○ cache miss: 'shared.txt' modified, executing
twoother
---
vt run: 3/5 cache hit (60%), 5/5 successful. (Run `vt run --last-details` for full details)
```
