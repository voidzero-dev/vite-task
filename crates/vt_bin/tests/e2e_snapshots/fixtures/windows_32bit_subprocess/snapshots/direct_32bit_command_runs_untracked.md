# direct_32bit_command_runs_untracked

On 64-bit Windows, a task whose root command is itself a 32-bit x86 executable (`SysWOW64\cmd.exe`) also skips DLL injection, runs untracked, and reports `UnsupportedProcessArchitecture` rather than failing the spawn.

## `vt run -v direct`

32-bit SysWOW64\cmd.exe spawned directly by vt; succeeds untracked and is not cached

```
$ C:/Windows/SysWOW64/cmd.exe /c echo from-32bit-direct
from-32bit-direct


━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━
    Vite+ Task Runner • Execution Summary
━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━

Statistics:   1 task • 0 cache hits • 1 cache miss
Performance:  0% cache hit rate

Task Details:
────────────────────────────────────────────────
  [1] windows-32bit-subprocess#direct: $ C:/Windows/SysWOW64/cmd.exe /c echo from-32bit-direct ✓
      → Not cached: automatic file tracking couldn't record everything this task did: cannot track 32-bit x86 process `<syswow64>\cmd.exe`. Configure `input` and `output` manually to enable caching.
━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━
```

## `vt run -v direct`

nothing was cached to replay

```
$ C:/Windows/SysWOW64/cmd.exe /c echo from-32bit-direct
from-32bit-direct


━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━
    Vite+ Task Runner • Execution Summary
━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━

Statistics:   1 task • 0 cache hits • 1 cache miss
Performance:  0% cache hit rate

Task Details:
────────────────────────────────────────────────
  [1] windows-32bit-subprocess#direct: $ C:/Windows/SysWOW64/cmd.exe /c echo from-32bit-direct ✓
      → Not cached: automatic file tracking couldn't record everything this task did: cannot track 32-bit x86 process `<syswow64>\cmd.exe`. Configure `input` and `output` manually to enable caching.
━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━
```
