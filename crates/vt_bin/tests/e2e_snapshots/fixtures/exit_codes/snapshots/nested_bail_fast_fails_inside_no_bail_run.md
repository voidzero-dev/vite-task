# nested_bail_fast_fails_inside_no_bail_run

A `vt run --bail` in a task's script fast-fails its own tasks even inside an outer `vt run --no-bail`, and the outer run keeps going. In the nested run, `fails-in-pair` and `hangs-in-pair` share a 2-way barrier, so the hanging task is running when the other fails. Completing without a timeout shows the nested run killed it. With a concurrency limit of 1, `runs-after-nested-bail` starts only after the nested run has failed, so it shows the outer run didn't fast-fail.

## `vt run --no-bail --concurrency-limit 1 nested-bail-then-more`

the nested run kills hangs-in-pair, and runs-after-nested-bail still runs

**Exit code:** 1

```
~/packages/pkg-c$ vtt barrier ../../.barrier pair 2 --exit=6 ⊘ cache disabled
~/packages/pkg-c$ vtt barrier ../../.barrier pair 2 --hang ⊘ cache disabled


~/packages/pkg-c$ vtt print the outer run keeps going
the outer run keeps going

---
vt run: 0/1 cache hit (0%), 1/3 successful. (Run `vt run --last-details` for full details)
```
