# copies_go_first_too

## `vt run a-lib#check`

```
~/packages/a-lib$ vtt fs list .
```

## `vtt rm packages/a-lib/extra.txt`

```
```

## `vt run --concurrency-limit 1 -r check`

one copy runs, and the others hit the cache

```
~/packages/a-lib$ vtt fs list . ○ cache miss: 'extra.txt' removed from 'packages/a-lib', executing

~/packages/a-lib$ vtt fs list . ◉ cache hit, replaying

~/packages/a-lib$ vtt fs list . ◉ cache hit, replaying

---
vt run: 2/3 cache hit (66%), 3/3 successful. (Run `vt run --last-details` for full details)
```
