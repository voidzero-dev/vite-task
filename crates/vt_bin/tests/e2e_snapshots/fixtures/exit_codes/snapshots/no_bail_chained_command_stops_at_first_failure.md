# no_bail_chained_command_stops_at_first_failure

With `--no-bail`, a `&&`-chained command still stops at its first failing sub-command.

## `vt run --no-bail pkg-a#chained`

first fails with exit code 3, second should not run

**Exit code:** 3

```
~/packages/pkg-a$ vtt exit 3
```
