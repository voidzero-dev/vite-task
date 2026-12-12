# branch_keeps_its_selector_among_newer_ones

A lookup tries eight selectors, and the lineages it reads take turns. The selector that a pull request's own branch lists stays among them when the default branch lists eight newer ones.

## `remote-cache-server start --pull-requests`

```
```

## `VP_REMOTE_CACHE=read-write ACTIONS_ID_TOKEN_REQUEST_TOKEN=pull-request VP_RUN_INTERNAL_HIDE_PENDING_UPLOADS=1 remote-cache-server run --github-actions vt run listed`

The pull request builds branch `feature` for `main`. Its run stores the result, the selector for `parts/a.txt`, and an index entry for `feature`.

```
$ vtt print-listed list.txt
a

[remote-cache] POST /fetch miss
[remote-cache] POST /fetch miss
[remote-cache] POST /fetch miss
[remote-cache] POST /fetch miss
[remote-cache] POST /store 200 shared
[remote-cache] POST /store 200 shared
[remote-cache] POST /store 200 shared
[remote-cache] POST /store 200 shared
```

## `vtt write-file list.txt parts/b.txt`

```
```

## `VP_REMOTE_CACHE=read-write VP_RUN_INTERNAL_HIDE_PENDING_UPLOADS=1 remote-cache-server run --github-actions vt run listed`

Eight pushes to `main` follow, each with another list, so the index of `main` gets eight selectors newer than the pull request's.

```
$ vtt print-listed list.txt ○ cache miss: 'list.txt' modified, executing
b

[remote-cache] POST /fetch miss
[remote-cache] POST /fetch miss
[remote-cache] POST /store 200
[remote-cache] POST /store 200
[remote-cache] POST /store 200
[remote-cache] POST /store 200
```

## `vtt write-file list.txt parts/c.txt`

```
```

## `VP_REMOTE_CACHE=read-write VP_RUN_INTERNAL_HIDE_PENDING_UPLOADS=1 remote-cache-server run --github-actions vt run listed`

```
$ vtt print-listed list.txt ○ cache miss: 'list.txt' modified, executing
c

[remote-cache] POST /fetch 200 exact [-]
[remote-cache] POST /fetch miss
[remote-cache] POST /fetch miss
[remote-cache] POST /store 200
[remote-cache] POST /store 200
[remote-cache] POST /store 200
[remote-cache] POST /store 200
```

## `vtt write-file list.txt parts/d.txt`

```
```

## `VP_REMOTE_CACHE=read-write VP_RUN_INTERNAL_HIDE_PENDING_UPLOADS=1 remote-cache-server run --github-actions vt run listed`

```
$ vtt print-listed list.txt ○ cache miss: 'list.txt' modified, executing
d

[remote-cache] POST /fetch 200 exact [-, -]
[remote-cache] POST /fetch miss
[remote-cache] POST /fetch miss
[remote-cache] POST /fetch miss
[remote-cache] POST /store 200
[remote-cache] POST /store 200
[remote-cache] POST /store 200
[remote-cache] POST /store 200
```

## `vtt write-file list.txt parts/e.txt`

```
```

## `VP_REMOTE_CACHE=read-write VP_RUN_INTERNAL_HIDE_PENDING_UPLOADS=1 remote-cache-server run --github-actions vt run listed`

```
$ vtt print-listed list.txt ○ cache miss: 'list.txt' modified, executing
e

[remote-cache] POST /fetch 200 exact [-, -, -]
[remote-cache] POST /fetch miss
[remote-cache] POST /fetch miss
[remote-cache] POST /fetch miss
[remote-cache] POST /fetch miss
[remote-cache] POST /store 200
[remote-cache] POST /store 200
[remote-cache] POST /store 200
[remote-cache] POST /store 200
```

## `vtt write-file list.txt parts/f.txt`

```
```

## `VP_REMOTE_CACHE=read-write VP_RUN_INTERNAL_HIDE_PENDING_UPLOADS=1 remote-cache-server run --github-actions vt run listed`

```
$ vtt print-listed list.txt ○ cache miss: 'list.txt' modified, executing
f

[remote-cache] POST /fetch 200 exact [-, -, -, -]
[remote-cache] POST /fetch miss
[remote-cache] POST /fetch miss
[remote-cache] POST /fetch miss
[remote-cache] POST /fetch miss
[remote-cache] POST /fetch miss
[remote-cache] POST /store 200
[remote-cache] POST /store 200
[remote-cache] POST /store 200
[remote-cache] POST /store 200
```

## `vtt write-file list.txt parts/g.txt`

```
```

## `VP_REMOTE_CACHE=read-write VP_RUN_INTERNAL_HIDE_PENDING_UPLOADS=1 remote-cache-server run --github-actions vt run listed`

```
$ vtt print-listed list.txt ○ cache miss: 'list.txt' modified, executing
g

[remote-cache] POST /fetch 200 exact [-, -, -, -, -]
[remote-cache] POST /fetch miss
[remote-cache] POST /fetch miss
[remote-cache] POST /fetch miss
[remote-cache] POST /fetch miss
[remote-cache] POST /fetch miss
[remote-cache] POST /fetch miss
[remote-cache] POST /store 200
[remote-cache] POST /store 200
[remote-cache] POST /store 200
[remote-cache] POST /store 200
```

## `vtt write-file list.txt parts/h.txt`

```
```

## `VP_REMOTE_CACHE=read-write VP_RUN_INTERNAL_HIDE_PENDING_UPLOADS=1 remote-cache-server run --github-actions vt run listed`

```
$ vtt print-listed list.txt ○ cache miss: 'list.txt' modified, executing
h

[remote-cache] POST /fetch 200 exact [-, -, -, -, -, -]
[remote-cache] POST /fetch miss
[remote-cache] POST /fetch miss
[remote-cache] POST /fetch miss
[remote-cache] POST /fetch miss
[remote-cache] POST /fetch miss
[remote-cache] POST /fetch miss
[remote-cache] POST /fetch miss
[remote-cache] POST /store 200
[remote-cache] POST /store 200
[remote-cache] POST /store 200
[remote-cache] POST /store 200
```

## `vtt write-file list.txt parts/i.txt`

```
```

## `VP_REMOTE_CACHE=read-write VP_RUN_INTERNAL_HIDE_PENDING_UPLOADS=1 remote-cache-server run --github-actions vt run listed`

```
$ vtt print-listed list.txt ○ cache miss: 'list.txt' modified, executing
i

[remote-cache] POST /fetch 200 exact [-, -, -, -, -, -, -]
[remote-cache] POST /fetch miss
[remote-cache] POST /fetch miss
[remote-cache] POST /fetch miss
[remote-cache] POST /fetch miss
[remote-cache] POST /fetch miss
[remote-cache] POST /fetch miss
[remote-cache] POST /fetch miss
[remote-cache] POST /fetch miss
[remote-cache] POST /store 200
[remote-cache] POST /store 200
[remote-cache] POST /store 200
[remote-cache] POST /store 200
```

## `vtt write-file list.txt parts/a.txt`

```
```

## `vt cache clean`

```
```

## `VP_REMOTE_CACHE=read-write ACTIONS_ID_TOKEN_REQUEST_TOKEN=pull-request VP_RUN_INTERNAL_HIDE_PENDING_UPLOADS=1 remote-cache-server run --github-actions vt run listed`

The pull request runs again on a machine without a local store, with the list of its first run. The lookup tries the selector that `feature` lists first, and the result of the first run hits.

```
$ vtt print-listed list.txt ◉ remote cache hit, replaying
a

---
vt run: remote cache hit.
[remote-cache] POST /fetch 200 exact [-, -, -, -, -, -, -, -]
[remote-cache] POST /fetch 200 exact [-]
[remote-cache] POST /fetch 200 exact [-]
[remote-cache] POST /fetch 200 exact [-]
[remote-cache] POST /fetch 200 exact [-]
[remote-cache] POST /fetch 200 exact [-]
[remote-cache] POST /fetch 200 exact [-]
[remote-cache] POST /fetch 200 exact [-]
[remote-cache] POST /fetch 200 exact [shared -]
[remote-cache] POST /fetch 200 exact [shared -]
[remote-cache] POST /fetch 200 exact [shared -]
[remote-cache] POST /fetch miss
[remote-cache] POST /fetch miss
[remote-cache] POST /fetch miss
[remote-cache] POST /fetch miss
[remote-cache] POST /fetch miss
[remote-cache] POST /fetch miss
[remote-cache] POST /fetch miss
[remote-cache] POST /store 200 shared
```

## `remote-cache-server stop`

```
```
