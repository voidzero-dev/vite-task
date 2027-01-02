# run_without_a_branch

A run without a branch of its own reads the results of the default branch and stores none. The run says so once, whatever the number of tasks.

## `remote-cache-server start`

```
```

## `VP_REMOTE_CACHE=read-write VP_RUN_INTERNAL_HIDE_PENDING_UPLOADS=1 GITHUB_REF_TYPE=tag GITHUB_REF_NAME=v1 remote-cache-server run --github-actions vt run check`

A job for the tag `v1`.

```
$ vtt print-file src/a.txt
1
$ vtt print done
done

---
vt run: 0/2 cache hit (0%), 2/2 successful. remote-cache-branches#check (and 1 more) not uploaded to the remote cache: the run isn't on a branch. (Run `vt run --last-details` for full details)
[remote-cache] POST /fetch 404
[remote-cache] POST /fetch 404
```

## `vt run --last-details`

The details say it for each task.

```

━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━
    Vite+ Task Runner • Execution Summary
━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━

Statistics:   2 tasks • 0 cache hits • 2 cache misses
Performance:  0% cache hit rate

Task Details:
────────────────────────────────────────────────
  [1] remote-cache-branches#check: $ vtt print-file src/a.txt ✓
      → Cache miss: no previous cache entry found
      ⚠ Not uploaded to the remote cache: the run isn't on a branch
  ·······················································
  [2] remote-cache-branches#check: $ vtt print done ✓
      → Cache miss: no previous cache entry found
      ⚠ Not uploaded to the remote cache: the run isn't on a branch
━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━━
```

## `vt cache clean`

```
```

## `VP_REMOTE_CACHE=read-write VP_RUN_INTERNAL_HIDE_PENDING_UPLOADS=1 remote-cache-server run --github-actions --summary vt run check`

A push to `main` stores the results.

```
$ vtt print-file src/a.txt
1
$ vtt print done
done

---
vt run: 0/2 cache hit (0%), 2/2 successful. (Run `vt run --last-details` for full details)
[remote-cache] POST /fetch 404 x2
[remote-cache] POST /store 200 x2
```

## `vt cache clean`

```
```

## `VP_REMOTE_CACHE=read-write VP_RUN_INTERNAL_HIDE_PENDING_UPLOADS=1 GITHUB_REF_TYPE=tag GITHUB_REF_NAME=v1 remote-cache-server run --github-actions vt run check`

Now the job for the tag hits.

```
$ vtt print-file src/a.txt ◉ remote cache hit, replaying
1
$ vtt print done ◉ remote cache hit, replaying
done

---
vt run: 2/2 cache hit (100%, 2 remote), 2/2 successful. (Run `vt run --last-details` for full details)
[remote-cache] POST /fetch 200 [-]
[remote-cache] POST /fetch 200 [-]
```

## `remote-cache-server stop`

```
```
