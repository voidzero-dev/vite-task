# large_selector_has_its_own_record

An index entry carries a small selector. `many` looks for 10,000 paths, and a selector of that size is stored under its own key, which a machine without it fetches.

## `remote-cache-server start`

```
```

## `VP_REMOTE_CACHE=read-write VP_RUN_INTERNAL_HIDE_PENDING_UPLOADS=1 remote-cache-server run --github-actions vt run many`

The run stores the result, the selector, an index entry for the main branch, and its manifest: one store more than for a selector the entry carries.

```
$ vtt stat-many 10000
stat 10000

[remote-cache] POST /fetch miss
[remote-cache] POST /fetch miss
[remote-cache] POST /store 200
[remote-cache] POST /store 200
[remote-cache] POST /store 200
[remote-cache] POST /store 200
```

## `vt cache clean`

```
```

## `remote-cache-server run vt run many`

The lookup reads the index, fetches the selector the entry names, and then the result.

```
$ vtt stat-many 10000 ◉ remote cache hit, replaying
stat 10000

---
vt run: remote cache hit.
[remote-cache] POST /fetch 200 exact [-]
[remote-cache] POST /fetch 200 exact [-]
[remote-cache] POST /fetch 200 exact [-]
[remote-cache] POST /fetch miss
```

## `remote-cache-server stop`

```
```
