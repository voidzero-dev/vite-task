# hit_keeps_the_outputs_of_another_target

A run of one target leaves the other target's folder alone, so a hit does too.

## `TARGET=client vt run build`

writes `dist/client`

```
$ vtt fs rm dist/{TARGET} copy targets/{TARGET} dist/{TARGET}
```

## `TARGET=server vt run build`

writes `dist/server` and leaves `dist/client`

```
$ vtt fs rm dist/{TARGET} copy targets/{TARGET} dist/{TARGET} ○ cache miss: env 'TARGET' changed, executing
```

## `TARGET=client vt run build`

a hit of the client's result

```
$ vtt fs rm dist/{TARGET} copy targets/{TARGET} dist/{TARGET} ◉ cache hit, replaying

---
vt run: cache hit.
```

## `vtt list-dir dist`

both targets are there

```
client
server
```

## `vtt print-file dist/server/index.txt`

```
server v1
```
