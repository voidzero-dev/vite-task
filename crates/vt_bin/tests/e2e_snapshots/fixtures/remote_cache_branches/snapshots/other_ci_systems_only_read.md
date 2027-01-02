# other_ci_systems_only_read

The CI job's script may have merged another branch into the one in `HEAD`, so its results aren't stored under that.

## `remote-cache-server start`

```
```

## `vtt write-file .git/HEAD 'ref: refs/heads/feat'`

```
```

## `VP_REMOTE_CACHE=read-write CI=true remote-cache-server run vt run build`

It reads the results of `feat` and `main`.

```
$ vtt cp src/a.txt output.txt

---
vt run: remote-cache-branches#build not uploaded to the remote cache: on CI, only GitHub Actions can upload. (Run `vt run --last-details` for full details)
[remote-cache] POST /fetch 404
```

## `remote-cache-server stop`

```
```
