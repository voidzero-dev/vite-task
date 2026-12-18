# no_cache_last_details

With `--no-cache`, `vt run` still saves the summary of its tasks for `vt run --last-details`. When a task deletes the cache folder, the run can't save the summary, so it doesn't tell the user to run `vt run --last-details`.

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

## `vt run --no-cache check-after-remove`

two tasks, and the first one deletes the cache folder: no hint

```
$ vtt rm -rf node_modules/.vite/task-cache ⊘ cache disabled

$ vtt print checked ⊘ cache disabled
checked

---
vt run: 2/2 successful.
```

## `vt run --last-details`

the run saved no summary

**Exit code:** 1

```
No previous run summary found. Run a task first to generate a summary.
```
