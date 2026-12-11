# expired_results

## `remote-cache-server start`

```
```

## `VP_REMOTE_CACHE=read-write VP_RUN_INTERNAL_HIDE_PENDING_UPLOADS=1 remote-cache-server run --github-actions vt run build`

```
$ vtt cp src/a.txt output.txt

[remote-cache] POST /fetch miss
[remote-cache] POST /fetch miss
[remote-cache] POST /fetch miss
[remote-cache] POST /store 200
[remote-cache] POST /store 200
```

## `vtt write-file src/a.txt 2`

```
```

## `VP_REMOTE_CACHE=read-write VP_RUN_INTERNAL_HIDE_PENDING_UPLOADS=1 remote-cache-server run --github-actions vt run build`

```
$ vtt cp src/a.txt output.txt ○ cache miss: 'src/a.txt' modified, executing

[remote-cache] POST /fetch miss
[remote-cache] POST /fetch miss
[remote-cache] POST /store 200
[remote-cache] POST /store 200
```

## `remote-cache-server expire-entry 2`

```
```

## `vt cache clean`

```
```

## `remote-cache-server run vt run build`

The result for 2 has expired, so the lookup finds nothing. The newest run manifest names that result, so the miss has no entry to compare with.

```
$ vtt cp src/a.txt output.txt

[remote-cache] POST /fetch 200 exact [-, -]
[remote-cache] POST /fetch miss
[remote-cache] POST /fetch miss
[remote-cache] POST /fetch miss
[remote-cache] POST /fetch miss
[remote-cache] POST /fetch miss
```

## `vtt write-file src/a.txt 1`

```
```

## `remote-cache-server run vt run build`

The result for 1 hasn't expired.

```
$ vtt cp src/a.txt output.txt ◉ remote cache hit, replaying

---
vt run: remote cache hit.
[remote-cache] POST /fetch 200 exact [1]
[remote-cache] GET /blob/1 200
```

## `remote-cache-server expire-entry 1`

```
```

## `vt cache clean`

```
```

## `remote-cache-server run vt run build`

The result for 1 has expired too, so the run misses.

```
$ vtt cp src/a.txt output.txt

[remote-cache] POST /fetch 200 exact [-, -]
[remote-cache] POST /fetch miss
[remote-cache] POST /fetch miss
[remote-cache] POST /fetch miss
[remote-cache] POST /fetch miss
[remote-cache] POST /fetch miss
```

## `remote-cache-server stop`

```
```
