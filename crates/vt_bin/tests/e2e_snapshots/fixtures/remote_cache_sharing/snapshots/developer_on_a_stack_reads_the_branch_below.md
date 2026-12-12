# developer_on_a_stack_reads_the_branch_below

On a developer machine, `gh stack`'s record names the branch below the checked-out one. The run reads that branch's index and accepts the results its pull request stored.

## `vtt write-file .git/HEAD 'ref: refs/heads/stacked'`

The checkout is on branch `stacked`.

```
```

## `vtt write-file .git/gh-stack '{"schemaVersion":1,"stacks":[{"trunk":{"branch":"main"},"branches":[{"branch":"feature"},{"branch":"stacked"}]}]}'`

`gh stack` recorded a stack on `main`: `feature`, then `stacked` on top of it.

```
```

## `remote-cache-server start --pull-requests`

```
```

## `VP_REMOTE_CACHE=read-write ACTIONS_ID_TOKEN_REQUEST_TOKEN=pull-request VP_RUN_INTERNAL_HIDE_PENDING_UPLOADS=1 remote-cache-server run --github-actions vt run read`

CI builds the pull request of `feature` and stores its result.

```
$ vtt print-file src/a.txt
1
[remote-cache] POST /fetch miss
[remote-cache] POST /fetch miss
[remote-cache] POST /fetch miss
[remote-cache] POST /fetch miss
[remote-cache] POST /store 200 shared:feature
[remote-cache] POST /store 200 shared:feature
[remote-cache] POST /store 200 shared:feature
```

## `vt cache clean`

As on another machine: the local store is empty.

```
```

## `remote-cache-server run vt run read`

The run reads the index of `stacked`, of `feature` and of `main`, names `protected`, `shared:stacked` and `shared:feature` in its fetch, and restores the result that the pull request of `feature` stored.

```
$ vtt print-file src/a.txt ◉ remote cache hit, replaying
1
---
vt run: remote cache hit.
[remote-cache] POST /fetch 200 exact [shared:feature -]
[remote-cache] POST /fetch 200 exact [shared:feature -]
[remote-cache] POST /fetch miss
[remote-cache] POST /fetch miss
```

## `remote-cache-server stop`

```
```
