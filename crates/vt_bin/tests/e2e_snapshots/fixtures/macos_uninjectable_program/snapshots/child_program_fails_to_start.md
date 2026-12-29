# child_program_fails_to_start

macOS doesn't load the preload library into the programs it ships, and there is no replacement for `zsh`. A tracked task that starts it gets an error, as if `zsh` weren't executable. The task goes on without it, so everything it did was tracked, and it is cached.

## `vt run child`

`zsh` fails to start, so `cat` runs

```
$ sh -c '/bin/zsh -c : 2> /dev/null || cat input.txt'
hello
```

## `vt run child`

cache hit

```
$ sh -c '/bin/zsh -c : 2> /dev/null || cat input.txt' ◉ cache hit, replaying
hello

---
vt run: cache hit.
```

## `vtt write-file input.txt changed`

change what `cat` read

```
```

## `vt run child`

cache miss

```
$ sh -c '/bin/zsh -c : 2> /dev/null || cat input.txt' ○ cache miss: 'input.txt' modified, executing
changed
```
