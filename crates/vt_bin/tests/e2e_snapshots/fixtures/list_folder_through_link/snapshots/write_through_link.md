# write_through_link

`link` links to `fixtures`. The task makes `link/app/gen`, writes `link/app/gen/a.txt` and lists the same folder as `fixtures/app`.

## `vtt symlink fixtures link`

```
```

## `vt run write-through-link`

```
$ vtt fs mkdir link/app/gen write link/app/gen/a.txt hi list fixtures/app
```

## `vtt rm -r fixtures/app/gen`

remove the output folder, as on a clean checkout

```
```

## `vt run write-through-link`

```
$ vtt fs mkdir link/app/gen write link/app/gen/a.txt hi list fixtures/app ◉ cache hit, replaying

---
vt run: cache hit.
```

## `vtt print-file fixtures/app/gen/a.txt`

```
hi
```

## `vtt write-file fixtures/app/notes.txt x`

other entries of the listing still count

```
```

## `vt run write-through-link`

```
$ vtt fs mkdir link/app/gen write link/app/gen/a.txt hi list fixtures/app ○ cache miss: 'notes.txt' added in 'fixtures/app', executing
```
