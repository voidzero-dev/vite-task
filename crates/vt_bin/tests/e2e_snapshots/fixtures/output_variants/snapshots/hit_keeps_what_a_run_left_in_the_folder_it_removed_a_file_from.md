# hit_keeps_what_a_run_left_in_the_folder_it_removed_a_file_from

The docs' build writes `site/stats.txt`, `site/robots.txt` and `site/docs/index.txt`. The app's build removes `site/stats.txt` by name and leaves `site/robots.txt`, and its result says so: a hit of the app keeps the docs' file there. The docs' first run met no file of the app, so the docs' build runs once more next to `site/app.txt` and leaves it, and so does a hit of that run's result.

## `TARGET=docs STALE=none.txt vt run layout`

writes `site/stats.txt`, `site/robots.txt` and `site/docs/index.txt`

```
$ vtt fs rm site/{STALE} copy layouts/{TARGET} site
```

## `TARGET=app STALE=stats.txt vt run layout`

removes `site/stats.txt`, and writes `site/app.txt` and `site/app/index.txt`

```
$ vtt fs rm site/{STALE} copy layouts/{TARGET} site ○ cache miss: envs 'STALE', 'TARGET' changed, executing
```

## `TARGET=app STALE=stats.txt vt run layout`

a hit of the app's result

```
$ vtt fs rm site/{STALE} copy layouts/{TARGET} site ◉ cache hit, replaying

---
vt run: cache hit.
```

## `vtt list-dir site`

`site/robots.txt` is still there

```
app
app.txt
docs
robots.txt
```

## `TARGET=docs STALE=none.txt vt run layout`

the docs' first result tells nothing about `site/app.txt`: the task runs, and leaves the file

```
$ vtt fs rm site/{STALE} copy layouts/{TARGET} site ○ cache miss: 'site' holds another run's outputs, executing
```

## `vtt rm site/stats.txt`

```
```

## `TARGET=docs STALE=none.txt vt run layout`

a hit of the docs' last result brings `site/stats.txt` back

```
$ vtt fs rm site/{STALE} copy layouts/{TARGET} site ◉ cache hit, replaying

---
vt run: cache hit.
```

## `vtt list-dir site`

next to `site/app.txt`

```
app
app.txt
docs
robots.txt
stats.txt
```
