# tool_env_states

`target` names its inputs and asks vt for `TARGET` while it runs. An env that a tool asks for is in no key, so the results of two values are entries of one key. A lookup is one fetch, and it takes the entry whose env matches.

## `remote-cache-server start`

```
```

## `TARGET=web VP_REMOTE_CACHE=read-write VP_RUN_INTERNAL_HIDE_PENDING_UPLOADS=1 remote-cache-server run --github-actions vt run target`

The lookup is one fetch: the task infers no inputs, so it has no index to read. The run stores the result and its manifest.

```
$ node scripts/target.mjs
TARGET=web

[remote-cache] POST /fetch miss
[remote-cache] POST /fetch miss
[remote-cache] POST /store 200
[remote-cache] POST /store 200
```

## `TARGET=node VP_REMOTE_CACHE=read-write VP_RUN_INTERNAL_HIDE_PENDING_UPLOADS=1 remote-cache-server run --github-actions vt run target`

The key is the same, so the fetch returns the result for web, whose env differs. The result for node becomes the key's second entry.

```
$ node scripts/target.mjs ○ cache miss: env 'TARGET' changed, executing
TARGET=node

[remote-cache] POST /fetch 200 exact [-]
[remote-cache] POST /store 200
[remote-cache] POST /store 200
```

## `vt cache clean`

```
```

## `TARGET=web remote-cache-server run vt run target`

One fetch returns both entries, newest first. The result for node fails its env check, and the one for web hits.

```
$ node scripts/target.mjs ◉ remote cache hit, replaying
TARGET=web

---
vt run: remote cache hit.
[remote-cache] POST /fetch 200 exact [-, -]
```

## `TARGET=node remote-cache-server run vt run target`

The local store holds the result for web alone, so the result for node comes from the same remote key.

```
$ node scripts/target.mjs ◉ remote cache hit, replaying
TARGET=node

---
vt run: remote cache hit.
[remote-cache] POST /fetch 200 exact [-, -]
```

## `TARGET=web remote-cache-server run vt run target`

The local store keeps a result per env state, so the result for web is still there. No request is sent.

```
$ node scripts/target.mjs ◉ cache hit, replaying
TARGET=web

---
vt run: cache hit.
```

## `TARGET=deno remote-cache-server run vt run target`

Neither entry has this value, so the run misses after one fetch. The last run here names the env that changed.

```
$ node scripts/target.mjs ○ cache miss: env 'TARGET' changed, executing
TARGET=deno

[remote-cache] POST /fetch 200 exact [-, -]
```

## `remote-cache-server stop`

```
```
