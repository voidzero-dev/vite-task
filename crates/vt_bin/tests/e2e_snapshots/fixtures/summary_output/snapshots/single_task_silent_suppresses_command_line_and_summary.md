# single_task_silent_suppresses_command_line_and_summary

`vt run --silent` on a cache hit should print only the task's own output — no command line, no cache-hit indicator, and no summary. The summary is still saved for `--last-details`.

## `vt run build`

first run, populate cache

```
~/packages/a$ vtt print built-a
built-a
```

## `vt run --silent build`

second run, cache hit → only task output

```
built-a
```

## `vt run --last-details`

summary of the silent run

```

━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━
    Vite+ Task Runner • Execution Summary
━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━

Statistics:   1 task • 1 cache hit • 0 cache misses
Performance:  100% cache hit rate

Task Details:
────────────────────────────────────────────────
  [1] @summary/a#build: ~/packages/a$ vtt print built-a ✓
      → Cache hit - output replayed -
━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━
```
