# filter_missing_task_with_if_present_exits_zero

A `--filter` that selects packages without the task exits 0 with `--if-present`.

## `vt run --filter @test/lib fail`

fails without the flag

**Exit code:** 1

```
error: Task "fail" not found
```

## `vt run --filter @test/lib --if-present fail`

exits 0 with the flag

```
```
