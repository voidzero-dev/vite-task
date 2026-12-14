# hit_keeps_what_a_failed_run_wrote_and_a_later_run_left

A hit doesn't remove the file of a failed run that a later run of the task left where it was: a compiler that reports an error can still write the outputs that its next run skips.

## `vt run log`

writes `logs/fail.txt`, then fails

**Exit code:** 1

```
$ vtt fs copy state logs rename logs/ok.txt logs/done.txt
vtt fs rename logs/ok.txt logs/done.txt: <os error>
```

## `vtt fs rename state/fail.txt state/ok.txt`

the input changes

```
```

## `vt run log`

writes `logs/done.txt` and leaves `logs/fail.txt`

```
$ vtt fs copy state logs rename logs/ok.txt logs/done.txt
```

## `vt run log`

a hit

```
$ vtt fs copy state logs rename logs/ok.txt logs/done.txt ◉ cache hit, replaying

---
vt run: cache hit.
```

## `vtt list-dir logs`

both files

```
done.txt
fail.txt
```
