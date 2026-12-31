# copies_of_a_task_take_turns

## `vt run check`

The first copy of build runs. The others hit its entries.

```
$ vtt print building
building

$ vtt cp -r src dist

$ vtt print building ◉ cache hit, replaying
building

$ vtt cp -r src dist ◉ cache hit, replaying

$ vtt print building ◉ cache hit, replaying
building

$ vtt cp -r src dist ◉ cache hit, replaying

$ vtt print building ◉ cache hit, replaying
building

$ vtt cp -r src dist ◉ cache hit, replaying

$ vtt print building ◉ cache hit, replaying
building

$ vtt cp -r src dist ◉ cache hit, replaying

$ vtt print building ◉ cache hit, replaying
building

$ vtt cp -r src dist ◉ cache hit, replaying

$ vtt print building ◉ cache hit, replaying
building

$ vtt cp -r src dist ◉ cache hit, replaying

$ vtt print building ◉ cache hit, replaying
building

$ vtt cp -r src dist ◉ cache hit, replaying

$ vtt print building ◉ cache hit, replaying
building

$ vtt cp -r src dist ◉ cache hit, replaying

$ vtt print building ◉ cache hit, replaying
building

$ vtt cp -r src dist ◉ cache hit, replaying

$ vtt print building ◉ cache hit, replaying
building

$ vtt cp -r src dist ◉ cache hit, replaying

$ vtt print building ◉ cache hit, replaying
building

$ vtt cp -r src dist ◉ cache hit, replaying

$ vtt print building ◉ cache hit, replaying
building

$ vtt cp -r src dist ◉ cache hit, replaying

$ vtt print building ◉ cache hit, replaying
building

$ vtt cp -r src dist ◉ cache hit, replaying

$ vtt print building ◉ cache hit, replaying
building

$ vtt cp -r src dist ◉ cache hit, replaying

$ vtt print building ◉ cache hit, replaying
building

$ vtt cp -r src dist ◉ cache hit, replaying

$ vtt print-file dist/0.txt dist/7.txt ⊘ cache disabled
file 0
file 7

---
vt run: 30/32 cache hit (93%), 33/33 successful. (Run `vt run --last-details` for full details)
```

## `vtt write-file src/0.txt changed`

```
```

## `vt run check`

Again, only the first copy runs, and dist has the change.

```
$ vtt print building ○ cache miss: 'src/0.txt' modified, executing
building

$ vtt cp -r src dist ○ cache miss: 'src/0.txt' modified, executing

$ vtt print building ◉ cache hit, replaying
building

$ vtt cp -r src dist ◉ cache hit, replaying

$ vtt print building ◉ cache hit, replaying
building

$ vtt cp -r src dist ◉ cache hit, replaying

$ vtt print building ◉ cache hit, replaying
building

$ vtt cp -r src dist ◉ cache hit, replaying

$ vtt print building ◉ cache hit, replaying
building

$ vtt cp -r src dist ◉ cache hit, replaying

$ vtt print building ◉ cache hit, replaying
building

$ vtt cp -r src dist ◉ cache hit, replaying

$ vtt print building ◉ cache hit, replaying
building

$ vtt cp -r src dist ◉ cache hit, replaying

$ vtt print building ◉ cache hit, replaying
building

$ vtt cp -r src dist ◉ cache hit, replaying

$ vtt print building ◉ cache hit, replaying
building

$ vtt cp -r src dist ◉ cache hit, replaying

$ vtt print building ◉ cache hit, replaying
building

$ vtt cp -r src dist ◉ cache hit, replaying

$ vtt print building ◉ cache hit, replaying
building

$ vtt cp -r src dist ◉ cache hit, replaying

$ vtt print building ◉ cache hit, replaying
building

$ vtt cp -r src dist ◉ cache hit, replaying

$ vtt print building ◉ cache hit, replaying
building

$ vtt cp -r src dist ◉ cache hit, replaying

$ vtt print building ◉ cache hit, replaying
building

$ vtt cp -r src dist ◉ cache hit, replaying

$ vtt print building ◉ cache hit, replaying
building

$ vtt cp -r src dist ◉ cache hit, replaying

$ vtt print building ◉ cache hit, replaying
building

$ vtt cp -r src dist ◉ cache hit, replaying

$ vtt print-file dist/0.txt dist/7.txt ⊘ cache disabled
changedfile 7

---
vt run: 30/32 cache hit (93%), 33/33 successful. (Run `vt run --last-details` for full details)
```

## `vtt rm -rf dist`

```
```

## `vt run check`

Every copy restores dist.

```
$ vtt print building ◉ cache hit, replaying
building

$ vtt cp -r src dist ◉ cache hit, replaying

$ vtt print building ◉ cache hit, replaying
building

$ vtt cp -r src dist ◉ cache hit, replaying

$ vtt print building ◉ cache hit, replaying
building

$ vtt cp -r src dist ◉ cache hit, replaying

$ vtt print building ◉ cache hit, replaying
building

$ vtt cp -r src dist ◉ cache hit, replaying

$ vtt print building ◉ cache hit, replaying
building

$ vtt cp -r src dist ◉ cache hit, replaying

$ vtt print building ◉ cache hit, replaying
building

$ vtt cp -r src dist ◉ cache hit, replaying

$ vtt print building ◉ cache hit, replaying
building

$ vtt cp -r src dist ◉ cache hit, replaying

$ vtt print building ◉ cache hit, replaying
building

$ vtt cp -r src dist ◉ cache hit, replaying

$ vtt print building ◉ cache hit, replaying
building

$ vtt cp -r src dist ◉ cache hit, replaying

$ vtt print building ◉ cache hit, replaying
building

$ vtt cp -r src dist ◉ cache hit, replaying

$ vtt print building ◉ cache hit, replaying
building

$ vtt cp -r src dist ◉ cache hit, replaying

$ vtt print building ◉ cache hit, replaying
building

$ vtt cp -r src dist ◉ cache hit, replaying

$ vtt print building ◉ cache hit, replaying
building

$ vtt cp -r src dist ◉ cache hit, replaying

$ vtt print building ◉ cache hit, replaying
building

$ vtt cp -r src dist ◉ cache hit, replaying

$ vtt print building ◉ cache hit, replaying
building

$ vtt cp -r src dist ◉ cache hit, replaying

$ vtt print building ◉ cache hit, replaying
building

$ vtt cp -r src dist ◉ cache hit, replaying

$ vtt print-file dist/0.txt dist/7.txt ⊘ cache disabled
changedfile 7

---
vt run: 32/32 cache hit (100%), 33/33 successful. (Run `vt run --last-details` for full details)
```
