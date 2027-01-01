# tasks_with_the_same_command

Tasks don't share results, even when they run the same command.

## `vt run script1`

cache miss

```
$ vtt print hello
hello
```

## `vt run script2`

cache miss without a reason: `script1`'s run isn't compared

```
$ vtt print hello
hello
```

## `vtt replace-file-content package.json '"script2": "vtt print hello"' '"script2": "vtt print world"'`

change script2

```
```

## `vt run script2`

cache miss, compared with the task's own run

```
$ vtt print world ○ cache miss: args changed, executing
world
```

## `vt run script1`

cache hit

```
$ vtt print hello ◉ cache hit, replaying
hello

---
vt run: cache hit.
```
