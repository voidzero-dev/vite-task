# rate_limited_reads

A 429 is a miss right away, and later reads aren't sent for a while. Uploads still are.

## `remote-cache-server start`

```
```

## `VP_REMOTE_CACHE=read-write VP_RUN_INTERNAL_HIDE_PENDING_UPLOADS=1 remote-cache-server run --github-actions --fault /fetch=429 vt run step4`

step1's fetch gets the 429. step2..step4 make no fetch, and all 4 stores succeed.

```
$ vtt print step1 ○ cache miss: remote cache fetch failed, executing
step1

$ vtt print step2 ○ cache miss: remote cache temporarily unavailable, executing
step2

$ vtt print step3 ○ cache miss: remote cache temporarily unavailable, executing
step3

$ vtt print step4 ○ cache miss: remote cache temporarily unavailable, executing
step4

---
vt run: 0/4 cache hit (0%), 4/4 successful. (Run `vt run --last-details` for full details)
[remote-cache] POST /fetch 429
[remote-cache] POST /store 200
[remote-cache] POST /store 200
[remote-cache] POST /store 200
[remote-cache] POST /store 200
```

## `vt run --last-details`

step1 reports HTTP status 429; step2..step4 report remote cache temporarily unavailable.

```

━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━
    Vite+ Task Runner • Execution Summary
━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━

Statistics:   4 tasks • 0 cache hits • 4 cache misses
Performance:  0% cache hit rate

Task Details:
────────────────────────────────────────────────
  [1] remote-cache-resilience#step1: $ vtt print step1 ✓
      → Cache miss: remote cache fetch failed
        ↳ HTTP status 429
        ↳ rate limited
  ·······················································
  [2] remote-cache-resilience#step2: $ vtt print step2 ✓
      → Cache miss: remote cache temporarily unavailable
  ·······················································
  [3] remote-cache-resilience#step3: $ vtt print step3 ✓
      → Cache miss: remote cache temporarily unavailable
  ·······················································
  [4] remote-cache-resilience#step4: $ vtt print step4 ✓
      → Cache miss: remote cache temporarily unavailable
━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━
```

## `remote-cache-server stop`

```
```
