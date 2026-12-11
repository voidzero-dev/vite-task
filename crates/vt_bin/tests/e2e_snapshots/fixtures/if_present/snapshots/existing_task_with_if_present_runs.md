# existing_task_with_if_present_runs

With `--if-present`, a task that exists runs as usual, and under `-r` packages that have it run while the others are skipped.

## `vt run --if-present @test/app#build`

```
~/packages/app$ vtt print built-app
built-app
```

## `vt run -r --if-present fail`

only @test/app has `fail`

**Exit code:** 3

```
~/packages/app$ vtt exit 3
```
