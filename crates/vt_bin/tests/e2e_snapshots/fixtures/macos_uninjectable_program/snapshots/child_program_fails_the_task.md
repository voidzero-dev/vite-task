# child_program_fails_the_task

When a task fails after a program it started couldn't be tracked, a note under its output names the program and says what to do.

## `vt run fails-alone`

`make` fails to start

**Exit code:** 126

```
$ sh -c /usr/bin/make
  /usr/bin/make
  ^
[ -c flag ]:1: Can't execute '/usr/bin/make': Permission denied
✗ vp blocked these programs because macOS doesn't let it track them:
    /usr/bin/make
  The task may have reported this as "Permission denied". If this caused the failure, try one of these:
  - Change the script or tool that runs them so it no longer does.
  - Install another build of them, such as from Homebrew, and use that instead.
  - Set `input` and `output` for this task in your Vite config. This turns off its automatic file tracking.
```

## `vt run --last-details`

names `make`

**Exit code:** 126

```

━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━
    Vite+ Task Runner • Execution Summary
━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━

Statistics:   1 task • 0 cache hits • 1 cache miss • 1 failed
Performance:  0% cache hit rate

Task Details:
────────────────────────────────────────────────
  [1] macos-uninjectable-program#fails-alone: $ sh -c /usr/bin/make ✗ (exit code: 126)
      → Cache miss: no previous cache entry found
      → Blocked `/usr/bin/make`: macOS doesn't let vp track it.
━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━
```
