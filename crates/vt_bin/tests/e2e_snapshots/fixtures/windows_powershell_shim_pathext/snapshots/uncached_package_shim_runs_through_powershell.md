# uncached_package_shim_runs_through_powershell

In a terminal, a package `.cmd` shim in `node_modules/.bin` that a task without caching runs is rewritten at plan time to invoke its `.ps1` sibling via `powershell.exe -File`.

## `vt run --no-cache probe`

rewritten to `powershell.exe -File probe-cli.ps1`; the shim launches `vtt.exe write-file` to write `marker.txt`

```
$ probe-cli ⊘ cache disabled
shim-ran
```

## `vtt print-file marker.txt`

marker is present only if the shim's `vtt.exe` launch succeeded

```
shim-ran
```
