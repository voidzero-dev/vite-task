# powershell_package_shim_keeps_pathext

Cached Windows tasks run with a sanitized environment. PowerShell needs `PATHEXT` in that environment to launch native executables — even when the executable name is written out with a `.exe` extension — so `PATHEXT` must be preserved in the default untracked env passthrough.

## `vt run probe-powershell`

the script launches `vtt.exe write-file` to write `marker.txt`

```
$ powershell -NoProfile -ExecutionPolicy Bypass -File node_modules/.bin/probe-cli.ps1
shim-ran
```

## `vtt print-file marker.txt`

marker is present only if the shim's `vtt.exe` launch succeeded

```
shim-ran
```
