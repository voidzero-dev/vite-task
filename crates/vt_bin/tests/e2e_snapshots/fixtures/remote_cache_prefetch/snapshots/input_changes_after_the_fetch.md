# input_changes_after_the_fetch

An entry that fit the files when it was fetched is not replayed once a dependency changed them.

## `remote-cache-server start`

```
```

## `VP_REMOTE_CACHE=read-write VP_RUN_INTERNAL_HIDE_PENDING_UPLOADS=1 remote-cache-server run --github-actions --summary vt run print`

Both tasks run and are uploaded.

```
$ vtt cp src/a.txt copy.txt

$ vtt print-file copy.txt
one
---
vt run: 0/2 cache hit (0%), 2/2 successful. (Run `vt run --last-details` for full details)
[remote-cache] POST /fetch 404 x2
[remote-cache] POST /store 200 x2
```

## `vt cache clean`

```
```

## `vtt write-file src/a.txt two`

copy.txt still has the content that print's uploaded entry was made from.

```
```

## `remote-cache-server run --summary vt run print`

copy misses and changes copy.txt, so print misses too and prints two.

```
$ vtt cp src/a.txt copy.txt ○ cache miss: 'src/a.txt' modified, executing

$ vtt print-file copy.txt ○ cache miss: 'copy.txt' modified, executing
two
---
vt run: 0/2 cache hit (0%), 2/2 successful. (Run `vt run --last-details` for full details)
[remote-cache] POST /fetch 200 exact [-] x1
[remote-cache] POST /fetch 200 exact [1] x1
```

## `remote-cache-server stop`

```
```
