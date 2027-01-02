# branch_reads_default_branch

A branch without its own results reads those of the default branch.

## `remote-cache-server start`

```
```

## `VP_REMOTE_CACHE=read-write VP_RUN_INTERNAL_HIDE_PENDING_UPLOADS=1 remote-cache-server run --github-actions vt run build`

A push to `main`.

```
$ vtt cp src/a.txt output.txt

[remote-cache] POST /fetch 404
[remote-cache] PUT /blob/1 200
[remote-cache] POST /store 200
```

## `vt cache clean`

```
```

## `VP_REMOTE_CACHE=read-write VP_RUN_INTERNAL_HIDE_PENDING_UPLOADS=1 GITHUB_REF_NAME=feat remote-cache-server run --github-actions vt run build`

The first push to `feat` hits what `main` stored.

```
$ vtt cp src/a.txt output.txt ◉ remote cache hit, replaying

---
vt run: remote cache hit.
[remote-cache] POST /fetch 200 [] [1]
[remote-cache] GET /blob/1 200
```

## `vtt write-file src/a.txt 2`

```
```

## `VP_REMOTE_CACHE=read-write VP_RUN_INTERNAL_HIDE_PENDING_UPLOADS=1 GITHUB_REF_NAME=feat remote-cache-server run --github-actions vt run build`

What changed is stored under `feat`.

```
$ vtt cp src/a.txt output.txt ○ cache miss: 'src/a.txt' modified, executing

[remote-cache] POST /fetch 200 [] [1]
[remote-cache] PUT /blob/2 200
[remote-cache] POST /store 200
```

## `vt cache clean`

```
```

## `VP_REMOTE_CACHE=read-write VP_RUN_INTERNAL_HIDE_PENDING_UPLOADS=1 GITHUB_REF_NAME=feat remote-cache-server run --github-actions vt run build`

`feat`'s own results come first.

```
$ vtt cp src/a.txt output.txt ◉ remote cache hit, replaying

---
vt run: remote cache hit.
[remote-cache] POST /fetch 200 [2] [1]
[remote-cache] GET /blob/2 200
```

## `remote-cache-server stop`

```
```
