# blocked_program_among_several_tasks

When the run has several tasks, the note names the task. `child` had a program blocked too, but succeeded.

## `vt run fails`

interleaved output

**Exit code:** 126

```
$ sh -c '/bin/zsh -c : 2> /dev/null || cat input.txt'
hello

$ sh -c '/usr/bin/make; /usr/bin/make'
  /usr/bin/make; /usr/bin/make
  ^
[ -c flag ]:1: Can't execute '/usr/bin/make': Permission denied
  /usr/bin/make; /usr/bin/make
                 ^
[ -c flag ]:1: Can't execute '/usr/bin/make': Permission denied
✗ vp blocked these programs in `macos-uninjectable-program#fails` because macOS doesn't let it track them:
    /usr/bin/make
  The task may have reported this as "Permission denied". If this caused the failure, try one of these:
  - Change the script or tool that runs them so it no longer does.
  - Install another build of them, such as from Homebrew, and use that instead.
  - Set `input` and `output` for this task in your Vite config. This turns off its automatic file tracking.

---
vt run: 0/2 cache hit (0%), 1/2 successful. (Run `vt run --last-details` for full details)
```

## `vt run --log=labeled fails`

labeled output

**Exit code:** 126

```
[macos-uninjectable-program#child] $ sh -c '/bin/zsh -c : 2> /dev/null || cat input.txt' ◉ cache hit, replaying
[macos-uninjectable-program#child] hello

[macos-uninjectable-program#fails] $ sh -c '/usr/bin/make; /usr/bin/make'
[macos-uninjectable-program#fails]   /usr/bin/make; /usr/bin/make
[macos-uninjectable-program#fails]   ^
[macos-uninjectable-program#fails] [ -c flag ]:1: Can't execute '/usr/bin/make': Permission denied
[macos-uninjectable-program#fails]   /usr/bin/make; /usr/bin/make
[macos-uninjectable-program#fails]                  ^
[macos-uninjectable-program#fails] [ -c flag ]:1: Can't execute '/usr/bin/make': Permission denied
✗ vp blocked these programs in `macos-uninjectable-program#fails` because macOS doesn't let it track them:
    /usr/bin/make
  The task may have reported this as "Permission denied". If this caused the failure, try one of these:
  - Change the script or tool that runs them so it no longer does.
  - Install another build of them, such as from Homebrew, and use that instead.
  - Set `input` and `output` for this task in your Vite config. This turns off its automatic file tracking.

---
vt run: 1/2 cache hit (50%), 1/2 successful. (Run `vt run --last-details` for full details)
```

## `vt run --log=grouped fails`

grouped output

**Exit code:** 126

```
[macos-uninjectable-program#child] $ sh -c '/bin/zsh -c : 2> /dev/null || cat input.txt' ◉ cache hit, replaying
── [macos-uninjectable-program#child] ──
hello

[macos-uninjectable-program#fails] $ sh -c '/usr/bin/make; /usr/bin/make'
── [macos-uninjectable-program#fails] ──
  /usr/bin/make; /usr/bin/make
  ^
[ -c flag ]:1: Can't execute '/usr/bin/make': Permission denied
  /usr/bin/make; /usr/bin/make
                 ^
[ -c flag ]:1: Can't execute '/usr/bin/make': Permission denied
✗ vp blocked these programs in `macos-uninjectable-program#fails` because macOS doesn't let it track them:
    /usr/bin/make
  The task may have reported this as "Permission denied". If this caused the failure, try one of these:
  - Change the script or tool that runs them so it no longer does.
  - Install another build of them, such as from Homebrew, and use that instead.
  - Set `input` and `output` for this task in your Vite config. This turns off its automatic file tracking.

---
vt run: 1/2 cache hit (50%), 1/2 successful. (Run `vt run --last-details` for full details)
```
