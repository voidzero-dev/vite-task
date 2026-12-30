# only_the_last_of_the_running_copies_is_stored

## `vt run -v join-all`

The first copy that exits isn't cached, the second is, and the third hits its entry.

```
$ vtt barrier .barrier joined 2
$ vtt barrier .barrier joined 2


$ vtt barrier .barrier joined 2 ◉ cache hit, replaying

$ vtt print done ⊘ cache disabled
done


━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━
    Vite+ Task Runner • Execution Summary
━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━

Statistics:   4 tasks • 1 cache hit • 2 cache misses • 1 cache disabled
Performance:  33% cache hit rate

Task Details:
────────────────────────────────────────────────
  [1] repeated-task-outputs#join: $ vtt barrier .barrier joined 2 ✓
      → Not cached yet: the same task was still running elsewhere in this run. It's cached when the last one succeeds.
  ·······················································
  [2] repeated-task-outputs#join: $ vtt barrier .barrier joined 2 ✓
      → Cache miss: no previous cache entry found
  ·······················································
  [3] repeated-task-outputs#join: $ vtt barrier .barrier joined 2 ✓
      → Cache hit - output replayed -
  ·······················································
  [4] repeated-task-outputs#join-all: $ vtt print done ✓
      → Cache disabled in task configuration
━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━
```
