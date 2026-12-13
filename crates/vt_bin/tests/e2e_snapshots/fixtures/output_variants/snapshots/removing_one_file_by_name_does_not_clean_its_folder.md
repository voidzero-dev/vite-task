# removing_one_file_by_name_does_not_clean_its_folder

The app's build removes `site/stats.txt` by name. One removal doesn't show that the build empties `site`: its result names the file it removed, and tells nothing about a file that came later. Next to the docs' `site/robots.txt`, which no run of the app has met, the app builds once more, and the file stays. The result of that run tells that the build left it, so a hit keeps it.

## `TARGET=server STALE=none.txt vt run layout`

writes `site/stats.txt` and `site/server/index.txt`

```
$ vtt fs rm site/{STALE} copy layouts/{TARGET} site
```

## `TARGET=app STALE=stats.txt vt run layout`

removes `site/stats.txt`, and writes `site/app.txt` and `site/app/index.txt`

```
$ vtt fs rm site/{STALE} copy layouts/{TARGET} site ○ cache miss: envs 'STALE', 'TARGET' changed, executing
```

## `TARGET=docs STALE=none.txt vt run layout`

writes `site/stats.txt`, `site/robots.txt` and `site/docs/index.txt`

```
$ vtt fs rm site/{STALE} copy layouts/{TARGET} site ○ cache miss: envs 'STALE', 'TARGET' changed, executing
```

## `vtt rm site/stats.txt`

the file that the app's build removes is gone already

```
```

## `TARGET=app STALE=stats.txt vt run layout`

the app's result tells nothing about the docs' files: the task runs

```
$ vtt fs rm site/{STALE} copy layouts/{TARGET} site ○ cache miss: 'site/docs' holds another run's outputs, executing
```

## `vtt list-dir site`

`site/robots.txt` is still there

```
app
app.txt
docs
robots.txt
server
```

## `TARGET=app STALE=stats.txt vt run layout`

a hit of the app's last result

```
$ vtt fs rm site/{STALE} copy layouts/{TARGET} site ◉ cache hit, replaying

---
vt run: cache hit.
```

## `vtt list-dir site`

with `site/robots.txt`

```
app
app.txt
docs
robots.txt
server
```

## `vtt print-file site/robots.txt`

```
robots of the docs
```
