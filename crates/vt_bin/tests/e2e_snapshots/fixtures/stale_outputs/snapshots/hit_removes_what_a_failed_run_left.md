# hit_removes_what_a_failed_run_left

The task copies `src` into `tmp` and renames `tmp/a.txt`. On the second state `src` has no `a.txt`, so the task fails after it wrote `tmp/b.txt`. A failed run stores no result, and the files it wrote are still the task's. The first result tells nothing about `tmp/b.txt`, so the task runs once more on the first state and removes the file. A hit of that run's result removes what the next failed run leaves.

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

the first result tells nothing about `tmp/b.txt`: the task runs, and removes `tmp`

```
$ vtt fs rm tmp copy src tmp rename tmp/a.txt tmp/done.txt ○ cache miss: 'tmp' holds another run's outputs, executing
```

## `vtt list-dir tmp`

```
done.txt
```

## `vtt fs rename src/a.txt src/b.txt`

the second state again

```
```

## `vt run flaky`

the task writes `tmp/b.txt` and fails again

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

the hit restores `tmp/done.txt` and removes `tmp/b.txt`, as the last run did

```
$ vtt fs rm tmp copy src tmp rename tmp/a.txt tmp/done.txt ◉ cache hit, replaying

---
vt run: cache hit.
```

## `vtt list-dir tmp`

```
done.txt
```
