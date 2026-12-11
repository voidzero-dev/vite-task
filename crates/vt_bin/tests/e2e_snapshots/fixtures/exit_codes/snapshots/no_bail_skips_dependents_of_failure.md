# no_bail_skips_dependents_of_failure

With `--no-bail`, a task that depends on a failed task still doesn't run.

## `vt run --no-bail -t check`

pkg-a fails, pkg-b is skipped

**Exit code:** 1

```
~/packages/pkg-a$ vtt exit 1
```
