# hit_keeps_another_target_below_the_folder_a_run_removed_a_file_from

The server's build writes `site/stats.txt` and `site/server/index.txt`. The client's build removes `site/stats.txt` by name and never touches `site/server`. Its result names the file it removed and tells that it left the folder below, so a hit of the client keeps the server's folder. The server's first run met no file of the client, so the server builds once more next to `site/client`, and a hit of that run's result keeps the client's folder.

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

the server's first result tells nothing about `site/client/index.txt`: the task runs, and leaves the file

```
$ vtt fs rm site/{STALE} copy layouts/{TARGET} site ○ cache miss: 'site/client' holds another run's outputs, executing
```

## `vtt rm site/stats.txt`

```
```

## `TARGET=server STALE=none.txt vt run layout`

a hit of the server's last result brings `site/stats.txt` back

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
