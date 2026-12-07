# read_invalid_endpoint

## `VP_REMOTE_CACHE_URL=ftp://cache.example/projects/test vt run build`

An unsupported URL scheme fails before running tasks.

**Exit code:** 1

```
error: Invalid value for VP_REMOTE_CACHE_URL
* URL scheme must be http or https
```
