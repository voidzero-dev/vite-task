# hit_cleans_only_where_the_run_of_its_result_did

`page` removes the paths that `clean.txt` lists, then copies `modes/<MODE>` into `pages`. The file is an input, so each of its states has results of its own, and each result tells what its own run did to the other mode's files. A hit of a result whose run left them leaves them, though a later run of the same mode removed them.

## `MODE=a vt run page`

`clean.txt` is empty: writes `pages/a.txt` and `pages/index.txt`

```
$ vtt fs rm-listed clean.txt copy modes/{MODE} pages
```

## `MODE=b vt run page`

writes `pages/b.txt` and `pages/index.txt`, and leaves `pages/a.txt`

```
$ vtt fs rm-listed clean.txt copy modes/{MODE} pages ○ cache miss: env 'MODE' changed, executing
```

## `vtt write-file clean.txt pages`

from now on a run empties `pages` first

```
```

## `MODE=a vt run page`

removes `pages`, then writes the files of `a`

```
$ vtt fs rm-listed clean.txt copy modes/{MODE} pages ○ cache miss: env 'MODE' changed, executing
```

## `MODE=b vt run page`

removes `pages`, then writes the files of `b`

```
$ vtt fs rm-listed clean.txt copy modes/{MODE} pages ○ cache miss: env 'MODE' changed, executing
```

## `vtt list-dir pages`

the files of `b` alone

```
b.txt
index.txt
```

## `vtt write-file clean.txt `

back to the first state: a run removes nothing

```
```

## `MODE=a vt run page`

the first result of `a` came from an empty folder, so nothing shows what its run does next to the files of `b`: the task runs

```
$ vtt fs rm-listed clean.txt copy modes/{MODE} pages ○ cache miss: 'pages' holds another run's outputs, executing
```

## `MODE=b vt run page`

a hit of the first result of `b`, whose run left the files of `a`

```
$ vtt fs rm-listed clean.txt copy modes/{MODE} pages ◉ cache hit, replaying

---
vt run: cache hit.
```

## `vtt list-dir pages`

`pages/a.txt` is still there

```
a.txt
b.txt
index.txt
```

## `vtt print-file pages/index.txt`

```
b
```
