# killed_task_gets_no_note

`killed` had a program blocked, but it failed because `exits-1` did, so no note is printed.

## `vt run one-fails`

`exits-1` fails while `killed` runs

**Exit code:** 1

```
$ vtt barrier .barrier sync 2 --exit=1
$ sh -c '/usr/bin/make 2> /dev/null; exec vtt barrier .barrier sync 2 --hang'


---
vt run: 0/2 cache hit (0%), 0/2 successful. (Run `vt run --last-details` for full details)
```
