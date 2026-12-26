# removes_files_matching_glob_on_unix

A cleanup script removes the files its glob matches.

## `vt run clean`

```
$ vtt print clean
clean

$ vtt rm *.txt

---
vt run: 0/2 cache hit (0%), 2/2 successful. (Run `vt run --last-details` for full details)
```

## `vtt list-dir .`

```
node_modules
package.json
packages
pnpm-workspace.yaml
snapshots
snapshots.toml
vite-task.json
```
