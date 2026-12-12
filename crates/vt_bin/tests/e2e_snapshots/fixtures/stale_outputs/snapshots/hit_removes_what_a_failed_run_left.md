# hit_removes_what_a_failed_run_left

The task copies `src` into `tmp` and renames `tmp/a.txt`. On the second state `src` has no `a.txt`, so the task fails after it wrote `tmp/b.txt`. A failed run stores no result, and the files it wrote are still the task's: the next hit removes them.

## `vt run flaky`

```
$ vtt fs rm tmp copy src tmp rename tmp/a.txt tmp/done.txt
```

## `vtt fs rename src/a.txt src/b.txt`

the inputs change: `src/a.txt` becomes `src/b.txt`

```
```

## `vt run flaky`

the task writes `tmp/b.txt`, then fails

**Exit code:** 1

```
$ vtt fs rm tmp copy src tmp rename tmp/a.txt tmp/done.txt ○ cache miss: 'a.txt' removed from 'src', executing
vtt fs rename tmp/a.txt tmp/done.txt: <os error>
```

## `vtt fs rename src/b.txt src/a.txt`

back to the first state

```
```

## `vt run flaky`

the hit restores `tmp/done.txt` and removes `tmp/b.txt`

```
$ vtt fs rm tmp copy src tmp rename tmp/a.txt tmp/done.txt ◉ cache hit, replaying

---
vt run: cache hit.
```

## `vtt list-dir tmp`

```
done.txt
```
