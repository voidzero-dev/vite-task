# dry_run_json_missing_task_with_if_present_prints_empty_plan

With `--dry-run --json`, a task no selected package has prints a plan with no tasks and exits 0. Stdout is captured so the JSON is on one line.

## `vtt pipe-stdout -- vt run --dry-run --json --if-present missing`

```
--- stdout ---
{"$schema":"<schema>","version":1,"workspaceRoot":"<workspace>","plan":{}}
```
