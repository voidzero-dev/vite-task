# terminal_reuses_run_without_terminal

A task that runs a shim in `node_modules/.bin` has the same cache entry with a terminal and without one, as in CI, in a Git hook or under a coding agent, whether its inputs are tracked or listed. `vtt pipe-stdin` runs it without one: stdin is a pipe. The shims are what pnpm generates for a tool whose interpreter is `vtt print-file`. `-v` prints why a run misses.

## `vtt pipe-stdin  -- vt run -v tracked`

cache miss

```
$ tool input.txt
#!/usr/bin/env -S vtt print-file
initial input


━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━
    Vite+ Task Runner • Execution Summary
━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━

Statistics:   1 task • 0 cache hits • 1 cache miss
Performance:  0% cache hit rate

Task Details:
────────────────────────────────────────────────
  [1] package-shim-in-terminal#tracked: $ tool input.txt ✓
      → Cache miss: no previous cache entry found
━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━
```

## `vtt pipe-stdin  -- vt run -v tracked`

cache hit without a terminal

```
$ tool input.txt ◉ cache hit, replaying
#!/usr/bin/env -S vtt print-file
initial input


━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━
    Vite+ Task Runner • Execution Summary
━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━

Statistics:   1 task • 1 cache hit • 0 cache misses
Performance:  100% cache hit rate

Task Details:
────────────────────────────────────────────────
  [1] package-shim-in-terminal#tracked: $ tool input.txt ✓
      → Cache hit - output replayed -
━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━
```

## `vt run -v tracked`

cache hit in a terminal

```
$ tool input.txt ◉ cache hit, replaying
#!/usr/bin/env -S vtt print-file
initial input


━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━
    Vite+ Task Runner • Execution Summary
━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━

Statistics:   1 task • 1 cache hit • 0 cache misses
Performance:  100% cache hit rate

Task Details:
────────────────────────────────────────────────
  [1] package-shim-in-terminal#tracked: $ tool input.txt ✓
      → Cache hit - output replayed -
━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━
```

## `vtt pipe-stdin  -- vt run -v listed`

cache miss

```
$ tool input.txt
#!/usr/bin/env -S vtt print-file
initial input


━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━
    Vite+ Task Runner • Execution Summary
━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━

Statistics:   1 task • 0 cache hits • 1 cache miss
Performance:  0% cache hit rate

Task Details:
────────────────────────────────────────────────
  [1] package-shim-in-terminal#listed: $ tool input.txt ✓
      → Cache miss: no previous cache entry found
━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━
```

## `vt run -v listed`

cache hit in a terminal

```
$ tool input.txt ◉ cache hit, replaying
#!/usr/bin/env -S vtt print-file
initial input


━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━
    Vite+ Task Runner • Execution Summary
━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━

Statistics:   1 task • 1 cache hit • 0 cache misses
Performance:  100% cache hit rate

Task Details:
────────────────────────────────────────────────
  [1] package-shim-in-terminal#listed: $ tool input.txt ✓
      → Cache hit - output replayed -
━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━
```

## `vtt replace-file-content input.txt initial changed`

```
```

## `vt run -v tracked`

cache miss: the input changed

```
$ tool input.txt ○ cache miss: 'input.txt' modified, executing
#!/usr/bin/env -S vtt print-file
changed input


━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━
    Vite+ Task Runner • Execution Summary
━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━

Statistics:   1 task • 0 cache hits • 1 cache miss
Performance:  0% cache hit rate

Task Details:
────────────────────────────────────────────────
  [1] package-shim-in-terminal#tracked: $ tool input.txt ✓
      → Cache miss: 'input.txt' modified
━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━
```

## `vt run -v listed`

cache miss: the input changed

```
$ tool input.txt ○ cache miss: 'input.txt' modified, executing
#!/usr/bin/env -S vtt print-file
changed input


━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━
    Vite+ Task Runner • Execution Summary
━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━

Statistics:   1 task • 0 cache hits • 1 cache miss
Performance:  0% cache hit rate

Task Details:
────────────────────────────────────────────────
  [1] package-shim-in-terminal#listed: $ tool input.txt ✓
      → Cache miss: 'input.txt' modified
━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━
```
