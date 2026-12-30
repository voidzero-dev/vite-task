# missing_input_is_fetched_once

## `remote-cache-server start`

```
```

## `VP_REMOTE_CACHE=read-write VP_RUN_INTERNAL_HIDE_PENDING_UPLOADS=1 remote-cache-server run --github-actions vt run build`

```
$ vtt write-file dist/output.txt built

[remote-cache] POST /fetch 404
[remote-cache] POST /store 200
```

## `vtt rm src/a.txt`

```
```

## `remote-cache-server run vt run build`

Another task could still restore the file, so the task is looked up again before it runs. The file is still missing then, so the remote cache isn't asked twice.

```
$ vtt write-file dist/output.txt built ○ cache miss: 'a.txt' removed from 'src', executing

[remote-cache] POST /fetch 200 exact [1]
```

## `remote-cache-server stop`

```
```
