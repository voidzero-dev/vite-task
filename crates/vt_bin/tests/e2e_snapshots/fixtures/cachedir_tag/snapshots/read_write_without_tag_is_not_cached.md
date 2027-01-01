# read_write_without_tag_is_not_cached

Without a `CACHEDIR.TAG`, the same rewrite is cached while the file stays as the task left it, but changing that file afterwards causes a cache miss.

## `vt run untagged`

```
$ vtt replace-file-content untagged/state.txt i !
```

## `vt run untagged`

cache hit: the file is as the task left it

```
$ vtt replace-file-content untagged/state.txt i ! ◉ cache hit, replaying

---
vt run: cache hit.
```

## `vtt replace-file-content untagged/state.txt i x`

```
```

## `vt run untagged`

cache miss: the untagged file changed

```
$ vtt replace-file-content untagged/state.txt i ! ○ cache miss: 'untagged/state.txt' modified, executing
```
