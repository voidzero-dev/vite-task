# runs_before_a_nested_run

## `vt run --concurrency-limit 1 -r nested`

```
~/packages/a$ vtt fs read input.txt

~/packages/c$ vtt print-file input.txt
c

---
vt run: 0/2 cache hit (0%), 2/2 successful. (Run `vt run --last-details` for full details)
```

## `vtt rm packages/a/input.txt`

```
```

## `vtt write-file packages/c/input.txt changed`

```
```

## `vt run --concurrency-limit 1 -r nested`

a runs before d's script does

```
~/packages/a$ vtt fs read input.txt ○ cache miss: 'input.txt' removed from 'packages/a', executing

~/packages/c$ vtt print-file input.txt ○ cache miss: 'packages/c/input.txt' modified, executing
changed
---
vt run: 0/2 cache hit (0%), 2/2 successful. (Run `vt run --last-details` for full details)
```
