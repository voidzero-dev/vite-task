# bail_env_false_keeps_running

`VP_RUN_BAIL=false` works like `--no-bail`. With a concurrency limit of 1, fail-3 and fail-5 run one after the other, so the second only runs if the first failure doesn't cancel the run.

## `VP_RUN_BAIL=false vt run --concurrency-limit 1 two-failures`

fail-3 and fail-5 both run

**Exit code:** 1

```
~/packages/pkg-c$ vtt exit 3

~/packages/pkg-c$ vtt exit 5

---
vt run: 0/2 cache hit (0%), 0/2 successful. (Run `vt run --last-details` for full details)
```
