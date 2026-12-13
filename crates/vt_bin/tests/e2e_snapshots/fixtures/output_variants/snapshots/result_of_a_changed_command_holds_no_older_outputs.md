# result_of_a_changed_command_holds_no_older_outputs

The task's command changes to one that writes nothing. Its result holds no file, though the outputs of the old command were there when it ran.

## `vt run emit`

writes `emitted/index.txt`

```
$ vtt fs copy targets/client emitted
```

## `vtt replace-file-content vite-task.json 'copy targets/client emitted' 'walk targets/client'`

the command now only reads

```
```

## `vt run emit`

writes nothing

```
$ vtt fs walk targets/client ○ cache miss: args changed, executing
```

## `vtt rm emitted/index.txt`

```
```

## `vt run emit`

a hit

```
$ vtt fs walk targets/client ◉ cache hit, replaying

---
vt run: cache hit.
```

## `vtt list-dir emitted`

nothing came back

```
```
