# index_lists_selectors

The files that `listed` reads depend on `list.txt`, so each list gives the task another selector. The index of the main branch lists them, and a machine without a selector finds the result through it.

## `remote-cache-server start`

```
```

## `VP_REMOTE_CACHE=read-write VP_RUN_INTERNAL_HIDE_PENDING_UPLOADS=1 remote-cache-server run --github-actions vt run listed`

The run stores the result, its selector, an index entry for the main branch, and its manifest.

```
$ vtt print-listed list.txt
a

[remote-cache] POST /fetch miss
[remote-cache] POST /fetch miss
[remote-cache] POST /store 200
[remote-cache] POST /store 200
[remote-cache] POST /store 200
[remote-cache] POST /store 200
```

## `vtt write-file list.txt parts/b.txt`

```
```

## `VP_REMOTE_CACHE=read-write VP_RUN_INTERNAL_HIDE_PENDING_UPLOADS=1 remote-cache-server run --github-actions vt run listed`

The list names another file, so this run has another selector. The index now lists both.

```
$ vtt print-listed list.txt ○ cache miss: 'list.txt' modified, executing
b

[remote-cache] POST /fetch 200 exact [-]
[remote-cache] POST /fetch miss
[remote-cache] POST /store 200
[remote-cache] POST /store 200
[remote-cache] POST /store 200
[remote-cache] POST /store 200
```

## `vt cache clean`

```
```

## `remote-cache-server run vt run listed`

The index lists two selectors. Both are fetched and observed here, and the result under the one that matches is a hit.

```
$ vtt print-listed list.txt ◉ remote cache hit, replaying
b

---
vt run: remote cache hit.
[remote-cache] POST /fetch 200 exact [-, -]
[remote-cache] POST /fetch 200 exact [-]
[remote-cache] POST /fetch 200 exact [-]
[remote-cache] POST /fetch 200 exact [-]
[remote-cache] POST /fetch miss
[remote-cache] POST /fetch miss
[remote-cache] POST /fetch miss
```

## `vtt write-file list.txt parts/a.txt`

```
```

## `remote-cache-server run vt run listed`

Both selectors are in the local store now, so the results they name are fetched together with the index. The result of the first run hits.

```
$ vtt print-listed list.txt ◉ remote cache hit, replaying
a

---
vt run: remote cache hit.
[remote-cache] POST /fetch 200 exact [-, -]
[remote-cache] POST /fetch 200 exact [-]
[remote-cache] POST /fetch miss
[remote-cache] POST /fetch miss
[remote-cache] POST /fetch miss
```

## `remote-cache-server stop`

```
```
