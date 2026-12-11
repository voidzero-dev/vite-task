# unknown_package_with_if_present_errors

`--if-present` only covers a missing task: a `package#task` specifier naming a package that doesn't exist still fails.

## `vt run --if-present nonexistent#build`

**Exit code:** 1

```
error: Package 'nonexistent' not found in the workspace
```
