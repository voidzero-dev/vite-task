# hit_leaves_another_target_as_it_is

A target's result holds that target's outputs alone: a hit of the server's result doesn't bring back the client that was there when the server was built.

## `TARGET=client vt run build`

```
$ vtt fs rm dist/{TARGET} copy targets/{TARGET} dist/{TARGET}
```

## `TARGET=server vt run build`

built next to client v1

```
$ vtt fs rm dist/{TARGET} copy targets/{TARGET} dist/{TARGET} ○ cache miss: env 'TARGET' changed, executing
```

## `vtt replace-file-content targets/client/index.txt v1 v2`

only the client changes

```
```

## `TARGET=client vt run build`

writes client v2

```
$ vtt fs rm dist/{TARGET} copy targets/{TARGET} dist/{TARGET} ○ cache miss: env 'TARGET' changed, executing
```

## `TARGET=server vt run build`

a hit of the server's result

```
$ vtt fs rm dist/{TARGET} copy targets/{TARGET} dist/{TARGET} ◉ cache hit, replaying

---
vt run: cache hit.
```

## `vtt print-file dist/client/index.txt`

the client is still v2

```
client v2
```

## `vtt print-file dist/server/index.txt`

```
server v1
```
