# branches_keep_their_own_entries

The namespace keeps one entry per key. Each branch has its own.

## `remote-cache-server start --entries-per-key 1`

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

## `vtt write-file src/a.txt 2`

```
```

## `VP_REMOTE_CACHE=read-write VP_RUN_INTERNAL_HIDE_PENDING_UPLOADS=1 GITHUB_REF_NAME=feat remote-cache-server run --github-actions vt run build`

The entry for `feat` leaves the one for `main` in place, which explains the miss.

```
$ vtt cp src/a.txt output.txt ○ cache miss: 'src/a.txt' modified, executing

[remote-cache] POST /fetch 200 [] [1]
[remote-cache] PUT /blob/2 200
[remote-cache] POST /store 200
```

## `vtt write-file src/a.txt 3`

```
```

## `VP_REMOTE_CACHE=read-write VP_RUN_INTERNAL_HIDE_PENDING_UPLOADS=1 GITHUB_REF_NAME=feat remote-cache-server run --github-actions vt run build`

With one key for all branches, this would push out the entry of `main`.

```
$ vtt cp src/a.txt output.txt ○ cache miss: 'src/a.txt' modified, executing

[remote-cache] POST /fetch 200 [2] [1]
[remote-cache] PUT /blob/3 200
[remote-cache] POST /store 200
```

## `vt cache clean`

```
```

## `vtt write-file src/a.txt 1`

```
```

## `VP_REMOTE_CACHE=read-write VP_RUN_INTERNAL_HIDE_PENDING_UPLOADS=1 remote-cache-server run --github-actions vt run build`

`main` still hits.

```
$ vtt cp src/a.txt output.txt ◉ remote cache hit, replaying

---
vt run: remote cache hit.
[remote-cache] POST /fetch 200 [1]
[remote-cache] GET /blob/1 200
```

## `vt cache clean`

```
```

## `vtt write-file src/a.txt 3`

```
```

## `VP_REMOTE_CACHE=read-write VP_RUN_INTERNAL_HIDE_PENDING_UPLOADS=1 GITHUB_REF_NAME=feat remote-cache-server run --github-actions vt run build`

So does `feat`.

```
$ vtt cp src/a.txt output.txt ◉ remote cache hit, replaying

---
vt run: remote cache hit.
[remote-cache] POST /fetch 200 [3] [1]
[remote-cache] GET /blob/3 200
```

## `remote-cache-server stop`

```
```
