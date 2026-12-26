# nested_run_filter_glob_selects_packages

A nested run matches an unquoted `--filter` glob itself on every platform. If a shell expanded it, the second folder would be read as the task name.

## `vt run filter`

```
~/packages/a$ vtt print built-a
~/packages/b$ vtt print built-b
built-a

built-b

---
vt run: 0/2 cache hit (0%), 2/2 successful. (Run `vt run --last-details` for full details)
```
