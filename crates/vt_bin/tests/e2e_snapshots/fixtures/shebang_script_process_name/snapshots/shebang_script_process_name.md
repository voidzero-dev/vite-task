# shebang_script_process_name

The task runs a `#!/bin/sh` script that prints its process name from `/proc/<pid>/stat`. The kernel names the process after the script, not its interpreter, and does so whether or not the task is tracked.

## `vt run untracked`

```
$ node -e "process.stdout.write(require('child_process').execFileSync('./print-name'))" ⊘ cache disabled
(print-name)
```

## `vt run tracked`

```
$ node -e "process.stdout.write(require('child_process').execFileSync('./print-name'))"
(print-name)
```
