# copies_of_a_task_restore_the_same_outputs

## `vt run build`

```
$ vtt cp -r src dist
```

## `vt run check`

Every copy of build hits the cache and restores dist.

```
$ vtt cp -r src dist ◉ cache hit, replaying

$ vtt cp -r src dist ◉ cache hit, replaying

$ vtt cp -r src dist ◉ cache hit, replaying

$ vtt cp -r src dist ◉ cache hit, replaying

$ vtt cp -r src dist ◉ cache hit, replaying

$ vtt cp -r src dist ◉ cache hit, replaying

$ vtt cp -r src dist ◉ cache hit, replaying

$ vtt cp -r src dist ◉ cache hit, replaying

$ vtt cp -r src dist ◉ cache hit, replaying

$ vtt cp -r src dist ◉ cache hit, replaying

$ vtt cp -r src dist ◉ cache hit, replaying

$ vtt cp -r src dist ◉ cache hit, replaying

$ vtt cp -r src dist ◉ cache hit, replaying

$ vtt cp -r src dist ◉ cache hit, replaying

$ vtt cp -r src dist ◉ cache hit, replaying

$ vtt cp -r src dist ◉ cache hit, replaying

$ vtt print-file dist/0.txt dist/7.txt ⊘ cache disabled
file 0
file 7

---
vt run: 16/16 cache hit (100%), 17/17 successful. (Run `vt run --last-details` for full details)
```

## `vtt rm -rf dist`

```
```

## `vt run check`

The same with dist gone.

```
$ vtt cp -r src dist ◉ cache hit, replaying

$ vtt cp -r src dist ◉ cache hit, replaying

$ vtt cp -r src dist ◉ cache hit, replaying

$ vtt cp -r src dist ◉ cache hit, replaying

$ vtt cp -r src dist ◉ cache hit, replaying

$ vtt cp -r src dist ◉ cache hit, replaying

$ vtt cp -r src dist ◉ cache hit, replaying

$ vtt cp -r src dist ◉ cache hit, replaying

$ vtt cp -r src dist ◉ cache hit, replaying

$ vtt cp -r src dist ◉ cache hit, replaying

$ vtt cp -r src dist ◉ cache hit, replaying

$ vtt cp -r src dist ◉ cache hit, replaying

$ vtt cp -r src dist ◉ cache hit, replaying

$ vtt cp -r src dist ◉ cache hit, replaying

$ vtt cp -r src dist ◉ cache hit, replaying

$ vtt cp -r src dist ◉ cache hit, replaying

$ vtt print-file dist/0.txt dist/7.txt ⊘ cache disabled
file 0
file 7

---
vt run: 16/16 cache hit (100%), 17/17 successful. (Run `vt run --last-details` for full details)
```
