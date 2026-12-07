# invalid_endpoint

## `VP_REMOTE_CACHE=read-write VP_REMOTE_CACHE_URL=cache.example/projects/test vt run build`

An invalid remote cache URL fails before running tasks.

**Exit code:** 1

```
error: Invalid value for VP_REMOTE_CACHE_URL
* relative URL without a base
```
