# hit_does_not_bring_back_a_removed_file_of_another_state_of_the_inputs

As `hit_leaves_a_newer_file_of_another_state_of_the_inputs`, after something else removed the server's folder: a hit of the client restores the client's file alone.

## `vtt write-file target.txt picks/server`

the input names the server

```
```

## `vt run pick`

writes `picked/server/out.txt`

```
$ vtt fs copy-listed target.txt picked
```

## `vtt write-file target.txt picks/client`

the input names the client

```
```

## `vt run pick`

writes `picked/client/out.txt`

```
$ vtt fs copy-listed target.txt picked ○ cache miss: 'target.txt' modified, executing
```

## `vtt rm -rf picked/server`

```
```

## `vtt rm picked/client/out.txt`

```
```

## `vt run pick`

a hit of the client's result

```
$ vtt fs copy-listed target.txt picked ◉ cache hit, replaying

---
vt run: cache hit.
```

## `vtt list-dir picked --recursive`

the client's file alone

```
out.txt
```
