# vite_build_tolerates_blocked_ps

A Vite plugin runs `/bin/ps`, which can't be tracked, and handles the error, so `vite build` succeeds. The run says nothing about `ps`, the detailed summary does, and the build is cached.

## `vt run --cache build-runs-ps`

`ps` fails to start, and the build succeeds

```
$ vite build --config vite.runs-ps.config.js
editor runs: unknown
```

## `vt run --last-details`

names `ps`

```

━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━
    Vite+ Task Runner • Execution Summary
━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━

Statistics:   1 task • 0 cache hits • 1 cache miss
Performance:  0% cache hit rate

Task Details:
────────────────────────────────────────────────
  [1] vite-build-cache-fixture#build-runs-ps: $ vite build --config vite.runs-ps.config.js ✓
      → Cache miss: no previous cache entry found
      → Blocked `/bin/ps`: macOS doesn't let vp track it. The task succeeded without it.
━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━
```

## `vtt rm dist/assets/main.js`

remove an output

```
```

## `vt run --cache build-runs-ps`

cache hit

```
$ vite build --config vite.runs-ps.config.js ◉ cache hit, replaying
editor runs: unknown

---
vt run: cache hit.
```

## `vtt stat-file dist/assets/main.js`

restored from the cache

```
dist/assets/main.js: exists
```

## `vt run --last-details`

nothing was blocked in a cache hit

```

━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━
    Vite+ Task Runner • Execution Summary
━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━

Statistics:   1 task • 1 cache hit • 0 cache misses
Performance:  100% cache hit rate

Task Details:
────────────────────────────────────────────────
  [1] vite-build-cache-fixture#build-runs-ps: $ vite build --config vite.runs-ps.config.js ✓
      → Cache hit - output replayed -
━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━
```
