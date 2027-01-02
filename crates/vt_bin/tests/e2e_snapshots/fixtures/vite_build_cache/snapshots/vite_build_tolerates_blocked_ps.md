# vite_build_tolerates_blocked_ps

`vite build` runs `/bin/ps` to read its own start time for the lock that keeps two builds of a project apart, and goes on without it when that fails. `ps` can't be tracked, so it fails to start, but the build succeeds and is cached. Only the detailed summary mentions `ps`.

## `vt run --cache build`

`ps` fails to start, and the build succeeds

```
$ vite build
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
  [1] vite-build-cache-fixture#build: $ vite build ✓
      → Cache miss: no previous cache entry found
      → Blocked `/bin/ps`: macOS doesn't let vp track it. The task succeeded without it.
━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━
```

## `vtt rm dist/assets/main.js`

remove an output

```
```

## `vt run --cache build`

cache hit

```
$ vite build ◉ cache hit, replaying

---
vt run: cache hit.
```

## `vtt stat-file dist/assets/main.js`

restored from the cache

```
dist/assets/main.js: exists
```
