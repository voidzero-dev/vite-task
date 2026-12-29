# manual_input_and_output_run_untracked

With `input` and `output` configured manually, nothing is tracked, so the same program runs and the task is cached.

## `vt run manual`

`zsh` runs

```
$ /bin/zsh -c 'cat input.txt'
hello
```

## `vt run manual`

cache hit

```
$ /bin/zsh -c 'cat input.txt' ◉ cache hit, replaying
hello

---
vt run: cache hit.
```
