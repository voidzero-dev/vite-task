# file_that_a_run_left_tells_nothing_about_another_file_of_its_folder

`site` lists its inputs, so no read of the output folder reaches its fingerprint. The app's build removes `site/stats.txt` by name. In a tree without that file the removal leaves no trace: the run's result tells that the build left the docs' `site/robots.txt`, and nothing about `site/stats.txt`. Once a hit of the docs has put `site/stats.txt` back, the app builds again and removes it, where a hit that kept every file of the folder would leave a file that no build of the app leaves.

## `TARGET=server STALE=none.txt vt run site`

writes `site/stats.txt` and `site/server/index.txt`

```
$ vtt fs rm site/{STALE} copy layouts/{TARGET} site
```

## `TARGET=app STALE=stats.txt vt run site`

removes `site/stats.txt`, and writes `site/app.txt` and `site/app/index.txt`

```
$ vtt fs rm site/{STALE} copy layouts/{TARGET} site ○ cache miss: envs 'STALE', 'TARGET' changed, executing
```

## `TARGET=docs STALE=none.txt vt run site`

writes `site/stats.txt`, `site/robots.txt` and `site/docs/index.txt`

```
$ vtt fs rm site/{STALE} copy layouts/{TARGET} site ○ cache miss: envs 'STALE', 'TARGET' changed, executing
```

## `vtt rm site/stats.txt`

the file that the app's build removes is gone already

```
```

## `TARGET=app STALE=stats.txt vt run site`

runs next to the docs' files, and finds no `site/stats.txt` to remove

```
$ vtt fs rm site/{STALE} copy layouts/{TARGET} site ○ cache miss: 'site/docs' holds another run's outputs, executing
```

## `TARGET=docs STALE=none.txt vt run site`

a hit, which puts `site/stats.txt` back

```
$ vtt fs rm site/{STALE} copy layouts/{TARGET} site ◉ cache hit, replaying

---
vt run: cache hit.
```

## `TARGET=app STALE=stats.txt vt run site`

the app's result tells nothing about `site/stats.txt`: the task runs

```
$ vtt fs rm site/{STALE} copy layouts/{TARGET} site ○ cache miss: 'site' holds another run's outputs, executing
```

## `vtt list-dir site`

without `site/stats.txt`

```
app
app.txt
docs
robots.txt
server
```

## `TARGET=docs STALE=none.txt vt run site`

a hit again

```
$ vtt fs rm site/{STALE} copy layouts/{TARGET} site ◉ cache hit, replaying

---
vt run: cache hit.
```

## `TARGET=app STALE=stats.txt vt run site`

a hit: its run removed `site/stats.txt`

```
$ vtt fs rm site/{STALE} copy layouts/{TARGET} site ◉ cache hit, replaying

---
vt run: cache hit.
```

## `vtt list-dir site`

without `site/stats.txt`

```
app
app.txt
docs
robots.txt
server
```
