# download_circuit_breaker

Three consecutive exhausted downloads open their circuit breaker although every fetch succeeds, and fetches go on while it's open.

## `remote-cache-server start`

```
```

## `VP_REMOTE_CACHE=read-write VP_RUN_INTERNAL_HIDE_PENDING_UPLOADS=1 remote-cache-server run --github-actions --summary vt run restore3`

restore1..restore3 are stored with an output archive, as blobs 1 to 3 in any order.

```
$ vtt write-file dist/1.txt restore1

$ vtt write-file dist/2.txt restore2

$ vtt write-file dist/3.txt restore3

---
vt run: 0/3 cache hit (0%), 3/3 successful. (Run `vt run --last-details` for full details)
[remote-cache] POST /fetch 404 x3
[remote-cache] POST /store 200 x3
```

## `VP_REMOTE_CACHE=read-write VP_RUN_INTERNAL_HIDE_PENDING_UPLOADS=1 remote-cache-server run --github-actions --summary vt run no-archive`

A second run stores restore4, so its blob, which is never requested, is number 4. no-archive is stored without one.

```
$ vtt write-file dist/1.txt restore1 ◉ cache hit, replaying

$ vtt write-file dist/2.txt restore2 ◉ cache hit, replaying

$ vtt write-file dist/3.txt restore3 ◉ cache hit, replaying

$ vtt write-file dist/4.txt restore4

$ vtt print no-archive
no-archive

---
vt run: 3/5 cache hit (60%), 5/5 successful. (Run `vt run --last-details` for full details)
[remote-cache] POST /fetch 404 x2
[remote-cache] POST /store 200 x2
```

## `vt cache clean`

```
```

## `vtt rm -rf dist`

```
```

## `VP_RUN_INTERNAL_REMOTE_CACHE_NO_BACKOFF=1 remote-cache-server run --always-fail /blob=503 --summary vt run no-archive`

restore1..restore3 exhaust 3 download attempts each and open the download breaker. restore4 skips the download after its fetch, and no-archive is still a hit.

```
$ vtt write-file dist/1.txt restore1 ○ cache miss: remote cache download failed, executing

$ vtt write-file dist/2.txt restore2 ○ cache miss: remote cache download failed, executing

$ vtt write-file dist/3.txt restore3 ○ cache miss: remote cache download failed, executing

$ vtt write-file dist/4.txt restore4 ○ cache miss: remote cache temporarily unavailable, executing

$ vtt print no-archive ◉ remote cache hit, replaying
no-archive

---
vt run: 1/5 cache hit (20%, 1 remote), 5/5 successful. (Run `vt run --last-details` for full details)
[remote-cache] GET /blob/1 503 x3
[remote-cache] GET /blob/2 503 x3
[remote-cache] GET /blob/3 503 x3
[remote-cache] POST /fetch 200 exact [-] x1
[remote-cache] POST /fetch 200 exact [1] x1
[remote-cache] POST /fetch 200 exact [2] x1
[remote-cache] POST /fetch 200 exact [3] x1
[remote-cache] POST /fetch 200 exact [4] x1
```

## `vt run --last-details`

restore1..restore3 report HTTP status 503; restore4 reports remote cache temporarily unavailable.

```

━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━
    Vite+ Task Runner • Execution Summary
━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━

Statistics:   5 tasks • 1 cache hit (1 remote) • 4 cache misses
Performance:  20% cache hit rate

Task Details:
────────────────────────────────────────────────
  [1] remote-cache-resilience#restore1: $ vtt write-file dist/1.txt restore1 ✓
      → Cache miss: remote cache download failed
        ↳ HTTP status 503
        ↳ busy
  ·······················································
  [2] remote-cache-resilience#restore2: $ vtt write-file dist/2.txt restore2 ✓
      → Cache miss: remote cache download failed
        ↳ HTTP status 503
        ↳ busy
  ·······················································
  [3] remote-cache-resilience#restore3: $ vtt write-file dist/3.txt restore3 ✓
      → Cache miss: remote cache download failed
        ↳ HTTP status 503
        ↳ busy
  ·······················································
  [4] remote-cache-resilience#restore4: $ vtt write-file dist/4.txt restore4 ✓
      → Cache miss: remote cache temporarily unavailable
  ·······················································
  [5] remote-cache-resilience#no-archive: $ vtt print no-archive ✓
      → Remote cache hit - output replayed -
━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━
```

## `remote-cache-server stop`

```
```
