# hit_keeps_the_outputs_of_another_target

A run of one target leaves the other target's folder alone, and its result says so: a hit does too. The client's first run met no file of the server, so the client builds once more next to `dist/server` before a result of it is used there.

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

the client's first result tells nothing about `dist/server/index.txt`: the task runs, and leaves the file

```
$ vtt fs rm dist/{TARGET} copy targets/{TARGET} dist/{TARGET} ○ cache miss: 'dist/server' holds another run's outputs, executing
```

## `TARGET=server vt run build`

a hit of the server's result

```
$ vtt fs rm dist/{TARGET} copy targets/{TARGET} dist/{TARGET} ◉ cache hit, replaying

---
vt run: cache hit.
```

## `TARGET=client vt run build`

a hit of the client's last result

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
