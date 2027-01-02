# direct_program_fails_to_start

A task whose command is a program that can't be tracked fails and says why.

## `vt run direct`

`zsh` is not started

**Exit code:** 1

```
$ /bin/zsh -c 'echo from-zsh'
✗ Failed to spawn process: cannot track `/bin/zsh`: macOS does not load injected libraries into it. Try one of these:
  - Install another build of it, such as from Homebrew, and use that in the command.
  - Set `input` and `output` for this task in your Vite config. This turns off its automatic file tracking.
```

## `vt run --last-details`

says why too

**Exit code:** 1

```

━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━
    Vite+ Task Runner • Execution Summary
━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━

Statistics:   1 task • 0 cache hits • 1 cache miss • 1 failed
Performance:  0% cache hit rate

Task Details:
────────────────────────────────────────────────
  [1] macos-uninjectable-program#direct: $ /bin/zsh -c 'echo from-zsh'
      → Cache miss: no previous cache entry found
      ✗ Error: Failed to spawn process
        ↳ cannot track `/bin/zsh`: macOS does not load injected libraries into it. Try one of these:
            - Install another build of it, such as from Homebrew, and use that in the command.
            - Set `input` and `output` for this task in your Vite config. This turns off its automatic file tracking.
━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━
```
