# recursive_missing_task_with_if_present_exits_zero

With `-r`, packages without the task are skipped as before; when none has it, `--if-present` exits 0 instead of failing.

## `vt run -r missing`

fails without the flag

**Exit code:** 1

```
error: Task "missing" not found
```

## `vt run -r --if-present missing`

exits 0 with the flag

```
```
