# no_cache_last_details

With `--no-cache`, `vt run` still saves the summary of its tasks for `vt run --last-details`.

## `vt run --no-cache check`

two tasks, and the hint

```
$ vtt print built ⊘ cache disabled
built

$ vtt print checked ⊘ cache disabled
checked

---
vt run: 2/2 successful. (Run `vt run --last-details` for full details)
```

## `vt run --last-details`

the summary of the run

```

━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━
    Vite+ Task Runner • Execution Summary
━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━

Statistics:   2 tasks • 0 cache hits • 0 cache misses • 2 cache disabled
Performance:  no task has caching enabled

Task Details:
────────────────────────────────────────────────
  [1] no-cache-leaves-cache-closed#build: $ vtt print built ✓
      → Cache disabled in task configuration
  ·······················································
  [2] no-cache-leaves-cache-closed#check: $ vtt print checked ✓
      → Cache disabled in task configuration
━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━
```
