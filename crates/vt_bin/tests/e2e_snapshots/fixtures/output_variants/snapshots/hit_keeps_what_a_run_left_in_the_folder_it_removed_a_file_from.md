# hit_keeps_what_a_run_left_in_the_folder_it_removed_a_file_from

The docs' build writes `site/stats.txt`, `site/robots.txt` and `site/docs/index.txt`. The app's build removes `site/stats.txt` by name and leaves `site/robots.txt`, so it spares `site`: a hit of the app keeps the docs' file there. No run showed what the docs' build does next to the app's files, and the app's build doesn't clean the folder, so a hit of the docs keeps `site/app.txt`.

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

a hit of the docs' result brings `site/stats.txt` back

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
