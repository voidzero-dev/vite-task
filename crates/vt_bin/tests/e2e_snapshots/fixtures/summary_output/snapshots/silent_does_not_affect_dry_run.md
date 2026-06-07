# silent_does_not_affect_dry_run

What `--dry-run` prints is the answer it was asked for, not noise around a task's output, so `--silent` leaves it alone, summary included.

## `vt run -s --dry-run -r build`

```
~/packages/a$ vtt print built-a
~/packages/b$ vtt print built-b

---
vt run: 0/2 cache hit (0%), nothing was run.
```
