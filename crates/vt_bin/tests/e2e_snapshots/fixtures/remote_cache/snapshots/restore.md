# restore

## `remote-cache-server start`

```
```

## `VP_REMOTE_CACHE=read-write VP_RUN_INTERNAL_HIDE_PENDING_UPLOADS=1 remote-cache-server run --github-actions vt run build`

```
$ vtt write-file dist/output.txt built

[remote-cache] POST /fetch miss
[remote-cache] POST /fetch miss
[remote-cache] POST /store 200
[remote-cache] POST /store 200
```

## `vt cache clean`

```
```

## `vtt rm -rf dist`

```
```

## `VP_REMOTE_CACHE=read-write remote-cache-server run --github-actions vt run build`

A remote hit downloads the output archive. The run stores no result, only its manifest.

```
$ vtt write-file dist/output.txt built ◉ remote cache hit, replaying

---
vt run: remote cache hit.
[remote-cache] POST /fetch 200 exact [1]
[remote-cache] GET /blob/1 200
[remote-cache] POST /store 200
```

## `vtt print-file dist/output.txt`

The outputs are restored.

```
built
```

## `remote-cache-server run vt run build`

The remote hit was recorded locally, so this is a local hit with no requests.

```
$ vtt write-file dist/output.txt built ◉ cache hit, replaying

---
vt run: cache hit.
```

## `vt cache clean`

```
```

## `vtt write-file src/a.txt changed`

```
```

## `remote-cache-server run vt run build`

No result is stored for the changed input. The newest run manifest lists the task's last run on the main branch, which matched other files under the input globs. The manifest holds a digest of them, so the miss reason names no file. No archive is downloaded.

```
$ vtt write-file dist/output.txt built ○ cache miss: input files changed, executing

[remote-cache] POST /fetch 200 exact [-, -]
[remote-cache] POST /fetch miss
[remote-cache] POST /fetch miss
```

## `remote-cache-server stop`

```
```
