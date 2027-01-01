# packages_with_their_own_tool

Two packages run the same shell command in the same directory, each with the `tool` in its own `node_modules/.bin`. The cache doesn't record which `tool` the shell finds, so one task must not replay the other's result.

## `vt run a#greet`

cache miss

```
$ tool | vtt read-stdin
tool of package a
```

## `vt run b#greet`

cache miss: runs package b's tool

```
$ tool | vtt read-stdin
tool of package b
```

## `vt run a#greet`

cache hit

```
$ tool | vtt read-stdin ◉ cache hit, replaying
tool of package a

---
vt run: cache hit.
```
