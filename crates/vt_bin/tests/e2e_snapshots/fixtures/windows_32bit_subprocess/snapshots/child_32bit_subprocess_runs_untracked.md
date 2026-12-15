# child_32bit_subprocess_runs_untracked

On 64-bit Windows, a tracked 64-bit task (`cmd.exe`) spawning a 32-bit x86 subprocess (`SysWOW64\cmd.exe`) cannot inject the 64-bit preload DLL into the child. Instead of invoking Detours' `rundll32.exe` cross-bitness helper (which pops up a RunDLL error dialog or kills the child), the preload reports `UnsupportedProcessArchitecture` over the tracking channel and lets the 32-bit child run untracked.

The task runs to completion cleanly, reports why automatic tracking could not cache it, and does not replay a partial trace on the next run.

## `vt run -v child`

64-bit cmd.exe spawns 32-bit SysWOW64\cmd.exe; succeeds untracked and is not cached

```
$ cmd.exe /c '%SystemRoot%\SysWOW64\cmd.exe' /c echo from-32bit-child
from-32bit-child


━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━
    Vite+ Task Runner • Execution Summary
━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━

Statistics:   1 task • 0 cache hits • 1 cache miss
Performance:  0% cache hit rate

Task Details:
────────────────────────────────────────────────
  [1] windows-32bit-subprocess#child: $ cmd.exe /c '%SystemRoot%\SysWOW64\cmd.exe' /c echo from-32bit-child ✓
      → Not cached: automatic file tracking couldn't record everything this task did: cannot track 32-bit x86 process `<syswow64>\cmd.exe`. Configure `input` and `output` manually to enable caching.
━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━
```

## `vt run -v child`

nothing was cached to replay

```
$ cmd.exe /c '%SystemRoot%\SysWOW64\cmd.exe' /c echo from-32bit-child
from-32bit-child


━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━
    Vite+ Task Runner • Execution Summary
━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━

Statistics:   1 task • 0 cache hits • 1 cache miss
Performance:  0% cache hit rate

Task Details:
────────────────────────────────────────────────
  [1] windows-32bit-subprocess#child: $ cmd.exe /c '%SystemRoot%\SysWOW64\cmd.exe' /c echo from-32bit-child ✓
      → Not cached: automatic file tracking couldn't record everything this task did: cannot track 32-bit x86 process `<syswow64>\cmd.exe`. Configure `input` and `output` manually to enable caching.
━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━
```
