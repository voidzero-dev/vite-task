# list_folder_through_link

`link` links to `fixtures`, like a package manager linking a workspace package into `node_modules`. The task makes `fixtures/app/gen`, writes `fixtures/app/gen/a.txt` and lists the same folder as `link/app`, like a test writing into its fixture and a module scan walking the package through its link.

## `vtt symlink fixtures link`

```
```

## `vt run list-through-link`

```
$ vtt fs mkdir fixtures/app/gen write fixtures/app/gen/a.txt hi list link/app
```

## `vtt rm -r fixtures/app/gen`

remove the output folder, as on a clean checkout

```
```

## `vt run list-through-link`

```
$ vtt fs mkdir fixtures/app/gen write fixtures/app/gen/a.txt hi list link/app ◉ cache hit, replaying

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

## `vt run list-through-link`

fspy records the listing at both paths, and either may report the change first

```
$ vtt fs mkdir fixtures/app/gen write fixtures/app/gen/a.txt hi list link/app ○ cache miss: 'notes.txt' added in '<link or fixtures>/app', executing
```
