# hit_leaves_a_newer_file_of_another_state_of_the_inputs

A result holds the files its run wrote and, of the files the task wrote earlier, those its run read. The client's run neither wrote nor read `picked/server/out.txt`, so the client's result doesn't hold it: a hit of the client leaves the file as the server's latest build made it.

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

## `vtt replace-file-content picks/server/out.txt v1 v2`

the server's source changes

```
```

## `vtt write-file target.txt picks/server`

the input names the server

```
```

## `vt run pick`

the server builds again and writes `v2`

```
$ vtt fs copy-listed target.txt picked ○ cache miss: 'target.txt' modified, executing
```

## `vtt write-file target.txt picks/client`

the input names the client

```
```

## `vt run pick`

a hit of the client's result

```
$ vtt fs copy-listed target.txt picked ◉ cache hit, replaying

---
vt run: cache hit.
```

## `vtt print-file picked/server/out.txt`

still the server's latest build

```
server v2
```

## `vtt print-file picked/client/out.txt`

```
client v1
```
