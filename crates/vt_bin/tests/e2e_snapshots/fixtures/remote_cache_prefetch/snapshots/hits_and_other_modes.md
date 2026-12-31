# hits_and_other_modes

Fetching early sends the same requests as looking each task up in turn.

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

## `vtt rm copy.txt`

```
```

## `remote-cache-server run --summary vt run --dry-run print`

A dry run fetches each entry once and downloads nothing.

```
$ vtt cp src/a.txt copy.txt ◉ remote cache hit
$ vtt print-file copy.txt ○ cache miss: 'copy.txt' removed from workspace root

---
vt run: 1/2 cache hit (50%, 1 remote), nothing was run.
[remote-cache] POST /fetch 200 exact [-] x1
[remote-cache] POST /fetch 200 exact [1] x1
```

## `remote-cache-server run --summary vt run --no-cache print`

Without the cache, nothing is requested.

```
$ vtt cp src/a.txt copy.txt ⊘ cache disabled

$ vtt print-file copy.txt ⊘ cache disabled
one
---
vt run: 2/2 successful. (Run `vt run --last-details` for full details)
```

## `vtt rm copy.txt`

```
```

## `remote-cache-server run --summary vt run print`

Both hit, although print's input only exists once copy's outputs are restored.

```
$ vtt cp src/a.txt copy.txt ◉ remote cache hit, replaying

$ vtt print-file copy.txt ◉ remote cache hit, replaying
one
---
vt run: 2/2 cache hit (100%, 2 remote), 2/2 successful. (Run `vt run --last-details` for full details)
[remote-cache] GET /blob/1 200 x1
[remote-cache] POST /fetch 200 exact [-] x1
[remote-cache] POST /fetch 200 exact [1] x1
```

## `remote-cache-server run --summary vt run print`

Local hits request nothing.

```
$ vtt cp src/a.txt copy.txt ◉ cache hit, replaying

$ vtt print-file copy.txt ◉ cache hit, replaying
one
---
vt run: 2/2 cache hit (100%), 2/2 successful. (Run `vt run --last-details` for full details)
```

## `vt cache clean`

```
```

## `vtt rm copy.txt`

```
```

## `remote-cache-server run --summary vt run --concurrency-limit 1 print`

One task at a time, with the same requests.

```
$ vtt cp src/a.txt copy.txt ◉ remote cache hit, replaying

$ vtt print-file copy.txt ◉ remote cache hit, replaying
one
---
vt run: 2/2 cache hit (100%, 2 remote), 2/2 successful. (Run `vt run --last-details` for full details)
[remote-cache] GET /blob/1 200 x1
[remote-cache] POST /fetch 200 exact [-] x1
[remote-cache] POST /fetch 200 exact [1] x1
```

## `remote-cache-server stop`

```
```
