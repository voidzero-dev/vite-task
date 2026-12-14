# fetch_env_keeps_a_result_per_value

A tracked env is in no cache key, so the results of two values are kept side by side. Going back to an earlier value hits.

## `PROBE_ENV=first vt run fetch-env`

first run records the result for PROBE_ENV=first

```
$ node scripts/fetch_env.mjs PROBE_ENV
served PROBE_ENV=first
process.env PROBE_ENV=(unset)
```

## `PROBE_ENV=second vt run fetch-env`

cache miss: tracked PROBE_ENV changed, and its result is kept beside the first

```
$ node scripts/fetch_env.mjs PROBE_ENV ○ cache miss: env 'PROBE_ENV' changed, executing
served PROBE_ENV=second
process.env PROBE_ENV=(unset)
```

## `PROBE_ENV=first vt run fetch-env`

cache hit: the result for PROBE_ENV=first is still there

```
$ node scripts/fetch_env.mjs PROBE_ENV ◉ cache hit, replaying
served PROBE_ENV=first
process.env PROBE_ENV=(unset)

---
vt run: cache hit.
```

## `PROBE_ENV=second vt run fetch-env`

cache hit: so is the result for PROBE_ENV=second

```
$ node scripts/fetch_env.mjs PROBE_ENV ◉ cache hit, replaying
served PROBE_ENV=second
process.env PROBE_ENV=(unset)

---
vt run: cache hit.
```
