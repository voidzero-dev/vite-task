# direct_program_fails_to_start

A task whose command is a program that can't be tracked fails and says why.

## `vt run direct`

`zsh` is not started

**Exit code:** 1

```
$ /bin/zsh -c 'echo from-zsh'
✗ Failed to spawn process: cannot track `/bin/zsh`: macOS does not load injected libraries into it. Configure `input` and `output` manually to run it without automatic file tracking.
```
