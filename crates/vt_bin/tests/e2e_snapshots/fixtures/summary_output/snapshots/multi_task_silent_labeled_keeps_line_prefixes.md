# multi_task_silent_labeled_keeps_line_prefixes

`vt run -r --silent --log labeled` should suppress the command lines but keep each output line's `[pkg#task]` prefix, which was asked for with `--log labeled` and tells the tasks' output apart.

## `vt run -r --silent --log labeled build`

```
[@summary/a#build] built-a
[@summary/b#build] built-b
```
