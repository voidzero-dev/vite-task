# package_task_specifier_missing_task_with_if_present_exits_zero

A `package#task` specifier whose package lacks the task exits 0 with `--if-present`.

## `vt run @test/lib#fail`

fails without the flag

**Exit code:** 1

```
error: Task "@test/lib#fail" not found
```

## `vt run --if-present @test/lib#fail`

exits 0 with the flag

```
```
