# unquoted_glob_expands_on_unix

The shell expands an unquoted glob, as it does under a package manager. Adding a matching file misses the cache.

## `vt run print`

```
$ vtt print *.txt
a.txt b.txt
```

## `vt run print`

```
$ vtt print *.txt ◉ cache hit, replaying
a.txt b.txt

---
vt run: cache hit.
```

## `vtt write-file c.txt c`

```
```

## `vt run print`

```
$ vtt print *.txt ○ cache miss: 'c.txt' added in workspace root, executing
a.txt b.txt c.txt
```
