# result_leaves_out_what_a_failed_run_wrote

The task copies `state` into `logs` and renames `logs/ok.txt`. Its first run writes `logs/fail.txt`, then fails. The run that succeeds leaves that file where it is. Its result doesn't hold the file and names it as left in place, so the result is used only where the file is: once the file is gone the task runs, and the file doesn't come back.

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

## `vtt list-dir logs`

```
done.txt
fail.txt
```

## `vtt rm logs/done.txt`

```
```

## `vtt rm logs/fail.txt`

```
```

## `vt run log`

a miss: the file its result left in place is gone, so the task runs

```
$ vtt fs copy state logs rename logs/ok.txt logs/done.txt ○ cache miss: 'fail.txt' removed from 'logs', executing
```

## `vtt list-dir logs`

`logs/done.txt` alone

```
done.txt
```
