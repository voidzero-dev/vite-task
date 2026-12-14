# task_runs_next_to_a_folder_its_result_tells_nothing_of

`bundle` removes `dist/<TARGET>` and writes it again. The server's first run met no file of the client, so its result tells nothing about `dist/client`. The result puts no file into that folder, and the cache still can't tell what the server's build does there: next to the client's file the server builds once more. The run leaves the file, and from then on a hit does too.

## `TARGET=server MODE=prod vt run bundle`

writes `dist/server`

```
$ vtt fs rm dist/{TARGET} copy bundles/{TARGET}-{MODE} dist/{TARGET}
```

## `TARGET=client MODE=dev vt run bundle`

writes `dist/client/dev.txt`

```
$ vtt fs rm dist/{TARGET} copy bundles/{TARGET}-{MODE} dist/{TARGET} ○ cache miss: envs 'MODE', 'TARGET' changed, executing
```

## `TARGET=client MODE=prod vt run bundle`

removes `dist/client`, then writes `dist/client/prod.txt`

```
$ vtt fs rm dist/{TARGET} copy bundles/{TARGET}-{MODE} dist/{TARGET} ○ cache miss: env 'MODE' changed, executing
```

## `TARGET=server MODE=prod vt run bundle`

the server's first result tells nothing about `dist/client/prod.txt`: the task runs, and leaves the file

```
$ vtt fs rm dist/{TARGET} copy bundles/{TARGET}-{MODE} dist/{TARGET} ○ cache miss: 'dist/client' holds another run's outputs, executing
```

## `TARGET=client MODE=prod vt run bundle`

a hit of the client's result

```
$ vtt fs rm dist/{TARGET} copy bundles/{TARGET}-{MODE} dist/{TARGET} ◉ cache hit, replaying

---
vt run: cache hit.
```

## `TARGET=server MODE=prod vt run bundle`

a hit of the server's last result

```
$ vtt fs rm dist/{TARGET} copy bundles/{TARGET}-{MODE} dist/{TARGET} ◉ cache hit, replaying

---
vt run: cache hit.
```

## `vtt list-dir dist --recursive`

the client's file is still there

```
prod.txt
server.txt
```
