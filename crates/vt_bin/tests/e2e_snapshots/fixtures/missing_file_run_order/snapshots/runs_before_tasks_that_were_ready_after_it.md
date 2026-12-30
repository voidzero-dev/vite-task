# runs_before_tasks_that_were_ready_after_it

## `vt run --concurrency-limit 1 -r check`

```
~/packages/a$ vtt fs read input.txt

~/packages/c$ vtt print-file input.txt
c

~/packages/b$ vtt print-file input.txt
b

---
vt run: 0/3 cache hit (0%), 3/3 successful. (Run `vt run --last-details` for full details)
```

## `vtt rm packages/a/input.txt`

```
```

## `vtt write-file packages/c/input.txt changed`

```
```

## `vt run --concurrency-limit 1 -r check`

a runs before c does

```
~/packages/a$ vtt fs read input.txt ○ cache miss: 'input.txt' removed from 'packages/a', executing

~/packages/b$ vtt print-file input.txt ◉ cache hit, replaying
b

~/packages/c$ vtt print-file input.txt ○ cache miss: 'packages/c/input.txt' modified, executing
changed
---
vt run: 1/3 cache hit (33%), 3/3 successful. (Run `vt run --last-details` for full details)
```
