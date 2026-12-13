# hit_leaves_a_folder_its_result_never_wrote_to

`bundle` removes `dist/<TARGET>` and writes it again. The client's run in mode `prod` removed what its mode `dev` put into `dist/client`. The server's result puts no file into that folder and tells nothing about it, so a hit of the server leaves `dist/client` as it is.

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

a hit of the server's result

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
