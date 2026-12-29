# unquoted_glob_stays_literal_on_windows

`cmd.exe` doesn't expand globs, so the program gets the pattern.

## `vt run print`

```
$ vtt print *.txt
*.txt
```
