# fail_if_no_match_with_if_present_errors

`--if-present` doesn't override `--fail-if-no-match`: a `--filter` that matches no packages still fails the run.

## `vt run --if-present --fail-if-no-match --filter nope build`

**Exit code:** 1

```
error: No packages matched the filter: nope
```
