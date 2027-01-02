# entries_of_other_configs

A task's entries share its key, whatever their `env` values and command. Only these differ here, not the input files.

## `remote-cache-server start`

```
```

## `VP_REMOTE_CACHE=read-write VP_RUN_INTERNAL_HIDE_PENDING_UPLOADS=1 MODE=a remote-cache-server run --github-actions vt run show`

```
$ vtt print one
one

[remote-cache] POST /fetch 404
[remote-cache] POST /store 200
```

## `VP_REMOTE_CACHE=read-write VP_RUN_INTERNAL_HIDE_PENDING_UPLOADS=1 MODE=b remote-cache-server run --github-actions vt run show`

The entry for `MODE` a is fetched and explains the miss.

```
$ vtt print one ○ cache miss: env 'MODE' changed, executing
one

[remote-cache] POST /fetch 200 [-]
[remote-cache] POST /store 200
```

## `vtt replace-file-content vite-task.json one two`

```
```

## `VP_REMOTE_CACHE=read-write VP_RUN_INTERNAL_HIDE_PENDING_UPLOADS=1 MODE=b remote-cache-server run --github-actions vt run show`

The newest entry explains the miss: only the command differs.

```
$ vtt print two ○ cache miss: args changed, executing
two

[remote-cache] POST /fetch 200 [-, -]
[remote-cache] POST /store 200
```

## `vtt replace-file-content vite-task.json two one`

```
```

## `vt cache clean`

```
```

## `MODE=a remote-cache-server run vt run show`

Of the three entries, only the oldest has this `MODE` and this command.

```
$ vtt print one ◉ remote cache hit, replaying
one

---
vt run: remote cache hit.
[remote-cache] POST /fetch 200 [-, -, -]
```

## `remote-cache-server stop`

```
```
