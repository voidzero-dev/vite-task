# failing_task_with_if_present_fails

`--if-present` doesn't hide failures: a task that exists and fails still fails the run with its exit code.

## `vt run --if-present @test/app#fail`

**Exit code:** 3

```
~/packages/app$ vtt exit 3
```
