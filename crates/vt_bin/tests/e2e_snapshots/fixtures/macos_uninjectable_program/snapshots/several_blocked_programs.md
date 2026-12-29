# several_blocked_programs

The note names each program once, and at most three.

## `vt run fails-many`

`zsh` was started twice

**Exit code:** 1

```
$ sh -c '(/bin/zsh; /bin/ksh; /bin/zsh; /bin/csh; /bin/dash; /bin/ps) 2> /dev/null; exit 1'
✗ vp blocked these programs because macOS doesn't let it track them:
    /bin/zsh
    /bin/ksh
    /bin/csh
    and 2 more
  The task may have reported this as "Permission denied". If this caused the failure, try one of these:
  - Change the script or tool that runs them so it no longer does.
  - Install another build of them, such as from Homebrew, and use that instead.
  - Set `input` and `output` for this task in your Vite config. This turns off its automatic file tracking.
```
