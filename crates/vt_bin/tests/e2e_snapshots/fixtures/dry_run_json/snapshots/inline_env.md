# inline_env

Two steps that run the same program with different leading env assignments differ only in `command`.

## `vtt pipe-stdout -- vt run --dry-run --json modes`

```
--- stdout ---
{"$schema":"<schema>","version":1,"workspaceRoot":"<workspace>","plan":{"modes":{"package":".","name":"modes","steps":[{"command":"MODE=a vtt print built","program":"<vtt>","args":["print","built"],"cache":{"status":"disabled"}},{"command":"MODE=b vtt print built","program":"<vtt>","args":["print","built"],"cache":{"status":"disabled"}}]}}}
```
