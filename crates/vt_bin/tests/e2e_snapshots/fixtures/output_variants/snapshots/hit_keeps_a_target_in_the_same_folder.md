# hit_keeps_a_target_in_the_same_folder

Two targets write into one folder, and both write `flat/common.txt`. Neither run removes a file, so a hit of one keeps the other's.

## `TARGET=client vt run flat`

writes `flat/client.txt` and `flat/common.txt`

```
$ vtt fs mkdir flat copy targets/{TARGET}/index.txt flat/{TARGET}.txt copy targets/common.txt flat/common.txt
```

## `TARGET=server vt run flat`

writes `flat/server.txt` and `flat/common.txt`

```
$ vtt fs mkdir flat copy targets/{TARGET}/index.txt flat/{TARGET}.txt copy targets/common.txt flat/common.txt ○ cache miss: env 'TARGET' changed, executing
```

## `TARGET=client vt run flat`

a hit of the client's result

```
$ vtt fs mkdir flat copy targets/{TARGET}/index.txt flat/{TARGET}.txt copy targets/common.txt flat/common.txt ◉ cache hit, replaying

---
vt run: cache hit.
```

## `vtt list-dir flat`

`flat/server.txt` is still there

```
client.txt
common.txt
server.txt
```
