# hit_keeps_another_target_below_the_folder_a_run_cleaned

The server's build writes `site/stats.txt` and `site/server/index.txt`. The client's build removes `site/stats.txt` and never touches `site/server`. It cleans `site` itself and spares the folder below it, so a hit of either keeps the other's folder.

## `TARGET=server STALE=none.txt vt run layout`

writes `site/stats.txt` and `site/server/index.txt`

```
$ vtt fs rm site/{STALE} copy layouts/{TARGET} site
```

## `TARGET=client STALE=stats.txt vt run layout`

removes `site/stats.txt`, and writes `site/client/index.txt`

```
$ vtt fs rm site/{STALE} copy layouts/{TARGET} site ○ cache miss: envs 'STALE', 'TARGET' changed, executing
```

## `TARGET=client STALE=stats.txt vt run layout`

a hit of the client's result

```
$ vtt fs rm site/{STALE} copy layouts/{TARGET} site ◉ cache hit, replaying

---
vt run: cache hit.
```

## `vtt list-dir site`

the server's folder is still there

```
client
server
```

## `vtt print-file site/server/index.txt`

```
server
```

## `TARGET=server STALE=none.txt vt run layout`

a hit of the server's result brings `site/stats.txt` back

```
$ vtt fs rm site/{STALE} copy layouts/{TARGET} site ◉ cache hit, replaying

---
vt run: cache hit.
```

## `vtt list-dir site`

next to the client's folder

```
client
server
stats.txt
```

## `vtt print-file site/client/index.txt`

```
client
```
