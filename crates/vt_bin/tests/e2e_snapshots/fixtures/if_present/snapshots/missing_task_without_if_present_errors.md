# missing_task_without_if_present_errors

Without `--if-present`, a task that no selected package has still fails with `Task not found`. Stdout is captured so the task list is printed instead of the interactive selector.

## `vtt pipe-stdout -- vt run missing`

**Exit code:** 1

```
--- stdout ---
Task "missing" not found.
```
