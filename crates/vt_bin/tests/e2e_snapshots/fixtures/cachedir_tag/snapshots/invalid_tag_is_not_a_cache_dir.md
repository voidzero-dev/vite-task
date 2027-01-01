# invalid_tag_is_not_a_cache_dir

A `CACHEDIR.TAG` with the wrong signature, or a directory named `CACHEDIR.TAG`, doesn't mark a cache directory, so changing a rewritten file afterwards still misses.

## `vt run invalid-signature`

```
$ vtt replace-file-content invalid-signature/state.txt i !
```

## `vtt replace-file-content invalid-signature/state.txt i x`

```
```

## `vt run invalid-signature`

cache miss: invalid tag

```
$ vtt replace-file-content invalid-signature/state.txt i ! ○ cache miss: 'invalid-signature/state.txt' modified, executing
```

## `vt run tag-is-dir`

```
$ vtt replace-file-content tag-is-dir/state.txt i !
```

## `vtt replace-file-content tag-is-dir/state.txt i x`

```
```

## `vt run tag-is-dir`

cache miss: tag is a directory

```
$ vtt replace-file-content tag-is-dir/state.txt i ! ○ cache miss: 'tag-is-dir/state.txt' modified, executing
```
