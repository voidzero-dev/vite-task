# hit_of_a_tool_that_empties_its_folder_file_by_file_removes_the_other_modes_files

`empty` looks at each file in `web` before it removes it, then writes `web/index.txt` again. It reads and writes that file in one run, as a tool does with a file it keeps state in. The run made the file anew, so the file carried nothing into it: the result holds every output of its run, and a hit of it removes the other mode's files as the run did.

## `MODE=dev vt run empty`

writes `web/index.txt` and `web/dev.txt`

```
$ vtt fs mkdir web clean web write web/index.txt {MODE} write web/{MODE}.txt {MODE}
```

## `MODE=production vt run empty`

looks at the files of `dev`, removes them, then writes `web/index.txt` and `web/production.txt`

```
$ vtt fs mkdir web clean web write web/index.txt {MODE} write web/{MODE}.txt {MODE} ○ cache miss: env 'MODE' changed, executing
```

## `MODE=dev vt run empty`

the first result of `dev` came from an empty folder, so nothing shows what its run does next to the files of `production`: the task runs

```
$ vtt fs mkdir web clean web write web/index.txt {MODE} write web/{MODE}.txt {MODE} ○ cache miss: 'web' holds another run's outputs, executing
```

## `MODE=production vt run empty`

a hit, which removes `web/dev.txt` as the run of its result did

```
$ vtt fs mkdir web clean web write web/index.txt {MODE} write web/{MODE}.txt {MODE} ◉ cache hit, replaying

---
vt run: cache hit.
```

## `vtt list-dir web`

the files of `production` alone

```
index.txt
production.txt
```

## `vtt print-file web/index.txt`

```
production
```

## `MODE=dev vt run empty`

a hit, which removes `web/production.txt`

```
$ vtt fs mkdir web clean web write web/index.txt {MODE} write web/{MODE}.txt {MODE} ◉ cache hit, replaying

---
vt run: cache hit.
```

## `vtt list-dir web`

the files of `dev` alone

```
dev.txt
index.txt
```

## `vtt print-file web/index.txt`

```
dev
```
